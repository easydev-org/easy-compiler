//! Flint backend (M1) — lower the AST to cranelift IR via `FunctionBuilder`
//! (no_std) and compile. Handles locals, assignment, if/while, integer
//! arithmetic/division/comparison, unary negation, and calls (FuncRef).
//!
//! Multi-function link: each function compiled separately; call relocations of
//! kind `X86CallPCRel4` (rel32 at the reloc offset) are patched after layout so
//! callees resolve to the right offsets in the combined code blob.

use crate::frontend::{BinOp, Block, Expr, Func, Program, Stmt};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{
    self, types, AbiParam, Block as CBlock, Function, InstBuilder, Signature, UserFuncName, Value,
};
use cranelift_codegen::isa::{self, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

pub fn make_isa() -> Result<Arc<dyn TargetIsa>, String> {
    let mut b = settings::builder();
    b.set("is_pic", "true").map_err(|e| alloc::format!("{}", e))?;
    let flags = settings::Flags::new(b);
    use core::str::FromStr;
    let triple = target_lexicon::Triple::from_str("x86_64-unknown-none")
        .map_err(|e| alloc::format!("{}", e))?;
    let isa_builder = isa::lookup(triple).map_err(|e| alloc::format!("{}", e))?;
    isa_builder.finish(flags).map_err(|e| alloc::format!("{}", e))
}

struct CompiledFn {
    bytes: Vec<u8>,
    /// (byte offset of rel32 field, callee function index)
    fixups: Vec<(usize, usize)>,
}

pub fn compile_with_entry(program: &Program, target: easy_elf::Target) -> Result<(Vec<u8>, u64), String> {
    let isa = make_isa()?;
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for (i, f) in program.funcs.iter().enumerate() { index.insert(f.name.clone(), i); }

    let mut compiled = Vec::with_capacity(program.funcs.len());
    let mut arity: BTreeMap<String, usize> = BTreeMap::new();
    for f in &program.funcs { arity.insert(f.name.clone(), f.params.len()); }
    for f in &program.funcs { compiled.push(compile_one(&*isa, f, &index, &arity)?); }

    let mut starts = Vec::with_capacity(compiled.len());
    let mut off = 0usize;
    for cf in &compiled { starts.push(off); off += cf.bytes.len(); }
    let mut body = Vec::with_capacity(off);
    for cf in &compiled { body.extend_from_slice(&cf.bytes); }

    for (fi, cf) in compiled.iter().enumerate() {
        let base = starts[fi];
        for &(field_off, target_idx) in &cf.fixups {
            let field_pos = base + field_off;
            let rel = starts[target_idx] as i64 - (field_pos as i64 + 4);
            body[field_pos..field_pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
    }

    // entry function = "main" if present, else index 0
    let entry_idx = index.get("main").copied().unwrap_or(0);
    let entry_off = starts[entry_idx] as u64;

    match target {
        easy_elf::Target::Easyos => Ok((body, entry_off)),
        easy_elf::Target::Linux => {
            let stub_len: i32 = 15;
            let mut stub = Vec::new();
            stub.push(0xe8);
            // call target = body + entry_off, which sits at stub_len + entry_off;
            // rel is from end-of-call (offset 5).
            let call_target = stub_len as i64 + entry_off as i64;
            stub.extend_from_slice(&((call_target - 5) as i32).to_le_bytes());
            stub.extend_from_slice(&[0x48, 0x89, 0xc7]); // mov rdi, rax
            stub.extend_from_slice(&[0xb8, 0x3c, 0x00, 0x00, 0x00]); // mov eax,60
            stub.extend_from_slice(&[0x0f, 0x05]); // syscall
            let mut code = stub;
            code.extend_from_slice(&body);
            Ok((code, 0)) // entry = stub at 0
        }
    }
}

fn compile_one(isa: &dyn TargetIsa, f: &Func, index: &BTreeMap<String, usize>, arity: &BTreeMap<String, usize>) -> Result<CompiledFn, String> {
    let mut sig = Signature::new(isa.default_call_conv());
    for _ in &f.params { sig.params.push(AbiParam::new(types::I64)); }
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig);

    // callee funcrefs (id encodes target index)
    let mut funcrefs: BTreeMap<String, ir::FuncRef> = BTreeMap::new();
    for (name, idx) in index.iter() {
        let nparams = *arity.get(name).unwrap_or(&0);
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..nparams { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sig_ref = func.import_signature(csig);
        let nref = func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: *idx as u32 });
        let fr = func.import_function(ir::ExtFuncData {
            name: ir::ExternalName::user(nref),
            signature: sig_ref,
            colocated: true,
        });
        funcrefs.insert(name.clone(), fr);
    }

    let mut ctx2 = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut ctx2);

    // entry block + params
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    let mut vars: BTreeMap<String, Variable> = BTreeMap::new();
    // bind params to vars
    for (i, (pname, _pty)) in f.params.iter().enumerate() {
        let var = Variable::from_u32(i as u32);
        fb.declare_var(var, types::I64);
        let val = fb.block_params(entry)[i];
        fb.def_var(var, val);
        vars.insert(pname.clone(), var);
    }

    {
        let mut bs = BuildState { vars: &mut vars, next_var: f.params.len() as u32, funcrefs: &funcrefs };
        bs.block(&mut fb, &f.body)?;
        let cur = fb.current_block().unwrap();
        if !fb.is_unreachable() {
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().return_(&[zero]);
            let _ = cur;
        }
    }
    fb.seal_all_blocks();
    fb.finalize();

    // snapshot user-named table (ref -> index) before moving func
    let mut user_idx: BTreeMap<u32, usize> = BTreeMap::new();
    {
        let table = func.params.user_named_funcs();
        for (i, un) in table.iter() {
            let key: u32 = i.as_u32();
            user_idx.insert(key, un.index as usize);
        }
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
            if matches!(r.kind, Reloc::X86CallPCRel4) {
                let key: u32 = target_ref.as_u32();
                if let Some(&idx) = user_idx.get(&key) {
                    fixups.push((r.offset as usize, idx));
                }
            }
        }
    }
    Ok(CompiledFn { bytes, fixups })
}

struct BuildState<'a> {
    vars: &'a mut BTreeMap<String, Variable>,
    next_var: u32,
    funcrefs: &'a BTreeMap<String, ir::FuncRef>,
}

impl<'a> BuildState<'a> {
    fn new_var(&mut self, fb: &mut FunctionBuilder, name: &str) -> Variable {
        let v = Variable::from_u32(self.next_var);
        self.next_var += 1;
        fb.declare_var(v, types::I64);
        self.vars.insert(name.into(), v);
        v
    }

    fn block(&mut self, fb: &mut FunctionBuilder, b: &Block) -> Result<(), String> {
        for s in &b.stmts { self.stmt(fb, s)?; }
        Ok(())
    }

    fn stmt(&mut self, fb: &mut FunctionBuilder, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Let { name, init } => {
                let v = self.expr(fb, init)?;
                let var = self.new_var(fb, name);
                fb.def_var(var, v);
            }
            Stmt::Assign { name, value } => {
                let v = self.expr(fb, value)?;
                let var = *self.vars.get(name).ok_or_else(|| alloc::format!("undef var {}", name))?;
                fb.def_var(var, v);
            }
            Stmt::Return(e) => {
                let v = match e { Some(x) => self.expr(fb, x)?, None => fb.ins().iconst(types::I64, 0) };
                fb.ins().return_(&[v]);
                // start a fresh unreachable block to keep building valid IR
                let dead = fb.create_block();
                fb.switch_to_block(dead);
                fb.seal_block(dead);
            }
            Stmt::Expr(e) => { self.expr(fb, e)?; }
            Stmt::FieldAssign { .. } => { return Err("flint: field assignment (M2) not yet implemented".to_string()); }
            Stmt::If { cond, then, els } => {
                let c = self.expr(fb, cond)?;
                let then_b = fb.create_block();
                let else_b = fb.create_block();
                let join = fb.create_block();
                fb.ins().brif(c, then_b, &[], else_b, &[]);
                fb.switch_to_block(then_b);
                self.block(fb, then)?;
                fb.ins().jump(join, &[]);
                fb.switch_to_block(else_b);
                if let Some(e) = els { self.block(fb, e)?; }
                fb.ins().jump(join, &[]);
                fb.switch_to_block(join);
                fb.seal_block(then_b);
                fb.seal_block(else_b);
                fb.seal_block(join);
            }
            Stmt::While { cond, body } => {
                let head = fb.create_block();
                let body_b = fb.create_block();
                let exit = fb.create_block();
                fb.ins().jump(head, &[]);
                fb.switch_to_block(head);
                let c = self.expr(fb, cond)?;
                fb.ins().brif(c, body_b, &[], exit, &[]);
                fb.switch_to_block(body_b);
                self.block(fb, body)?;
                fb.ins().jump(head, &[]);
                fb.switch_to_block(exit);
                fb.seal_block(head);
                fb.seal_block(body_b);
                fb.seal_block(exit);
            }
        }
        Ok(())
    }

    fn expr(&mut self, fb: &mut FunctionBuilder, e: &Expr) -> Result<Value, String> {
        match e {
            Expr::Int(v) => Ok(fb.ins().iconst(types::I64, *v)),
            Expr::Bool(b) => Ok(fb.ins().iconst(types::I64, if *b { 1 } else { 0 })),
            Expr::Var(name) => {
                let var = *self.vars.get(name).ok_or_else(|| alloc::format!("undef var {}", name))?;
                Ok(fb.use_var(var))
            }
            Expr::Unary { neg, e } => { let v = self.expr(fb, e)?; if *neg { Ok(fb.ins().ineg(v)) } else { Ok(v) } }
            Expr::Binary { op, lhs, rhs } => {
                let l = self.expr(fb, lhs)?;
                let r = self.expr(fb, rhs)?;
                Ok(match op {
                    BinOp::Add => fb.ins().iadd(l, r),
                    BinOp::Sub => fb.ins().isub(l, r),
                    BinOp::Mul => fb.ins().imul(l, r),
                    BinOp::Div => fb.ins().sdiv(l, r),
                    BinOp::Rem => fb.ins().srem(l, r),
                    BinOp::Eq => fb.ins().icmp(ir::condcodes::IntCC::Equal, l, r),
                    BinOp::Ne => fb.ins().icmp(ir::condcodes::IntCC::NotEqual, l, r),
                    BinOp::Lt => fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, l, r),
                    BinOp::Gt => fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, l, r),
                    BinOp::Le => fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, l, r),
                    BinOp::Ge => fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, l, r),
                })
            }
            Expr::Field { .. } => Err("flint: struct field access (M2) not yet implemented".to_string()),
            Expr::AddrOf(_) => Err("flint: address-of (M2) not yet implemented".to_string()),
            Expr::Call { name, args } => {
                let fr = *self.funcrefs.get(name).ok_or_else(|| alloc::format!("undef fn {}", name))?;
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.expr(fb, a)?); }
                let call = fb.ins().call(fr, &vals);
                match fb.inst_results(call).get(0) {
                    Some(v) => Ok(*v),
                    None => Ok(fb.ins().iconst(types::I64, 0)),
                }
            }
        }
    }
}
