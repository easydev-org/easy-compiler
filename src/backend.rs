//! Backend: lower the easy-language AST to cranelift IR and compile to x86-64
//! machine code, in `no_std`. This is the language-independent part; only the
//! `lower_expr` mapping from AST to IR is language-specific.

use crate::frontend::{Expr, Program};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{types, AbiParam, Function, InstBuilder, Signature, UserFuncName};
use cranelift_codegen::isa::{self, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;

/// Build the x86-64 `TargetIsa` for easyos user programs.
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


/// Compile with an explicit OS entry wrapper. Returns (code, entry_off).
///
/// * Easyos: the first user function IS the entry (kernel enters it directly).
/// * Linux: prepend a `_start` stub that calls the user entry then exits via the
///   Linux `exit` syscall (rax=60, rdi=return value), so the ELF runs natively.
pub fn compile_with_entry(program: &Program, target: easy_elf::Target) -> Result<(Vec<u8>, u64), String> {
    let isa = make_isa()?;
    let mut body: Vec<u8> = Vec::new();
    for func in &program.funcs {
        body.extend_from_slice(&compile_func(&*isa, func)?);
    }
    match target {
        easy_elf::Target::Easyos => Ok((body, 0)),
        easy_elf::Target::Linux => {
            // _start stub (14 bytes):
            //   e8 <rel32>      call body        (rel32 = body_off - (stub_end))
            //   48 89 c7        mov rdi, rax     ; exit code = return value
            //   b8 3c 00 00 00  mov eax, 60      ; SYS_exit
            //   0f 05           syscall
            // body starts right after the stub; entry offset = stub length.
            // layout: [e8][rel32][48 89 c7][b8 3c 00 00 00][0f 05] = 1+4+3+5+2 = 15 bytes
            let mut stub: Vec<u8> = Vec::new();
            let stub_len: i64 = 15;
            stub.push(0xe8);
            // rel32 = (body_off=stub_len) - (end of call instr = 5) = stub_len - 5
            let rel = (stub_len - 5) as i32;
            stub.extend_from_slice(&rel.to_le_bytes());
            stub.extend_from_slice(&[0x48, 0x89, 0xc7]);       // mov rdi, rax
            stub.extend_from_slice(&[0xb8, 0x3c, 0x00, 0x00, 0x00]); // mov eax, 60
            stub.extend_from_slice(&[0x0f, 0x05]);             // syscall
            let mut code = stub;
            code.extend_from_slice(&body);
            // entry is the _start STUB at offset 0 (the stub calls the body).
            Ok((code, 0))
        }
    }
}

/// Compile a program to a flat code blob (machine code of all functions laid out
/// contiguously). Entry is the first function. Returns the code bytes.
pub fn compile(program: &Program) -> Result<Vec<u8>, String> {
    let isa = make_isa()?;
    let mut code: Vec<u8> = Vec::new();
    for func in &program.funcs {
        let bytes = compile_func(&*isa, func)?;
        code.extend_from_slice(&bytes);
    }
    Ok(code)
}

fn compile_func(isa: &dyn TargetIsa, func: &crate::frontend::Func) -> Result<Vec<u8>, String> {
    let mut sig = Signature::new(isa.default_call_conv());
    sig.returns.push(AbiParam::new(types::I64));
    let mut f = Function::with_name_signature(UserFuncName::user(0, 0), sig);
    {
        let block = f.stencil.dfg.make_block();
        f.stencil.layout.append_block(block);
        let mut cur = FuncCursor::new(&mut f).at_bottom(block);
        let v = lower_expr(&mut cur, &func.body);
        cur.ins().return_(&[v]);
    }
    let _ = &func.name;
    let mut ctx = Context::for_function(f);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    Ok(compiled.code_buffer().to_vec())
}

fn lower_expr(cur: &mut FuncCursor, e: &Expr) -> cranelift_codegen::ir::Value {
    match e {
        Expr::Int(v) => cur.ins().iconst(types::I64, *v),
        Expr::Add(a, b) => {
            let l = lower_expr(cur, a);
            let r = lower_expr(cur, b);
            cur.ins().iadd(l, r)
        }
        Expr::Sub(a, b) => {
            let l = lower_expr(cur, a);
            let r = lower_expr(cur, b);
            cur.ins().isub(l, r)
        }
        Expr::Mul(a, b) => {
            let l = lower_expr(cur, a);
            let r = lower_expr(cur, b);
            cur.ins().imul(l, r)
        }
    }
}
