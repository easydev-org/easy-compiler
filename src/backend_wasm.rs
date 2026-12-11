//! WebAssembly code-generation backend: lowers the shared stack IR directly to a
//! `.wasm` module — **no cranelift, no new crates** (the workspace is offline).
//!
//! This backend exists to *prove IR portability*: the same [`crate::ir::Program`] that
//! the cranelift backend turns into x86-64 machine code is here encoded as a portable
//! WebAssembly binary runnable in a browser / edge runtime / Node.
//!
//! ## Mapping strategy
//! Our IR is a stack machine and wasm is a stack machine, so most ops map 1:1. The one
//! mismatch is control flow: our IR uses *arbitrary* `Jmp`/`Jz` targets (flat program
//! counters), while wasm has only *structured* control flow. We bridge that with the
//! classic **dispatch-loop** technique:
//!
//! ```text
//! block $exit
//!  loop $dispatch
//!   block $b_0
//!    block $b_1
//!     ...
//!      block $b_{n-1}
//!        br_table [0,1,…,n-1] (pc)      ; dispatch to instruction `pc`
//!      end ; code 0 ; br $dispatch
//!     end  ; code 1 ; br $dispatch
//!     ...
//!  end    ; end loop
//! end     ; end exit
//! ```
//!
//! The IR operand stack lives in **linear memory** (an `i64` stack addressed by a shared
//! `sp` global) so values persist across the dispatch back-edge. IR locals
//! (`Stash`/`Load`) map to wasm locals (params are copied into their slots at entry).
//! Function calls (`Call`) map to wasm `call` (native recursion).
//!
//! Supported subset: integers/bools, arithmetic/logic/compare, locals, `Dup`/`Pop`,
//! `Jmp`/`Jz`/`Jnz`, `Call`/`Return`, `Print` (host import), `Halt`. Objects, strings,
//! vectors, domains, generators and actors remain on the native/interpreter path.

use crate::ir::{Func, Instr, Program};
use crate::target::{Backend, Output, Tier};
use alloc::string::String;
use alloc::vec::Vec;

/// The WebAssembly backend.
pub struct WasmBackend;

const T_I64: u8 = 0x7e;
const T_I32: u8 = 0x7f;

// opcodes
const OP_BLOCK: u8 = 0x02;
const OP_LOOP: u8 = 0x03;
const OP_IF: u8 = 0x04;
const OP_ELSE: u8 = 0x05;
const OP_END: u8 = 0x0b;
const OP_BR: u8 = 0x0c;
const OP_BR_TABLE: u8 = 0x0e;
const OP_RETURN: u8 = 0x0f;
const OP_CALL: u8 = 0x10;
const OP_DROP: u8 = 0x1a;
const OP_SELECT: u8 = 0x1b;
const OP_LOCAL_GET: u8 = 0x20;
const OP_LOCAL_SET: u8 = 0x21;
const OP_GLOBAL_GET: u8 = 0x23;
const OP_GLOBAL_SET: u8 = 0x24;
const OP_I64_STORE: u8 = 0x37;
const OP_I64_LOAD: u8 = 0x29;
const OP_I32_CONST: u8 = 0x41;
const OP_I64_CONST: u8 = 0x42;
const OP_I32_EQZ: u8 = 0x45;
const OP_I32_ADD: u8 = 0x6a;
const OP_I32_SUB: u8 = 0x6b;
const OP_I32_AND: u8 = 0x71;
const OP_I32_OR: u8 = 0x72;
const OP_I64_ADD: u8 = 0x7c;
const OP_I64_SUB: u8 = 0x7d;
const OP_I64_MUL: u8 = 0x7e;
const OP_I64_DIV_S: u8 = 0x7f;
const OP_I64_REM_S: u8 = 0x80;
const OP_I64_EQZ: u8 = 0x50;
const OP_I64_EQ: u8 = 0x51;
const OP_I64_NE: u8 = 0x52;
const OP_I64_LT_S: u8 = 0x53;
const OP_I64_GT_S: u8 = 0x55;
const OP_I64_LE_S: u8 = 0x57;
const OP_I64_GE_S: u8 = 0x59;
const OP_I64_EXTEND_I32_U: u8 = 0xad;
const BLOCK_EMPTY: u8 = 0x40;

// ---------------- low-level encoder ----------------

fn uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn sleb(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        let sign = byte & 0x40 != 0;
        let done = (v == 0 && !sign) || (v == -1 && sign);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn lget(o: &mut Vec<u8>, i: u32) {
    o.push(OP_LOCAL_GET);
    uleb(o, i as u64);
}
fn lset(o: &mut Vec<u8>, i: u32) {
    o.push(OP_LOCAL_SET);
    uleb(o, i as u64);
}
fn gget(o: &mut Vec<u8>, i: u32) {
    o.push(OP_GLOBAL_GET);
    uleb(o, i as u64);
}
fn gset(o: &mut Vec<u8>, i: u32) {
    o.push(OP_GLOBAL_SET);
    uleb(o, i as u64);
}
fn i32c(o: &mut Vec<u8>, v: i32) {
    o.push(OP_I32_CONST);
    sleb(o, v as i64);
}
fn i64c(o: &mut Vec<u8>, v: i64) {
    o.push(OP_I64_CONST);
    sleb(o, v);
}
fn memarg(o: &mut Vec<u8>) {
    uleb(o, 3); // align = 2^3 (8 bytes)
    uleb(o, 0); // offset 0
}

// ---------------- local layout ----------------
//
// wasm locals:  params 0..np-1  (declared in the signature)
//   t     = np
//   ret   = np+1
//   a0..2 = np+2 .. np+4
//   slot s = np+5+s         (params copied in at entry)
//   pc    = np+5+nslots     (i32)
//   base  = pc+1            (i32)
//   height= pc+2            (i32)

struct Locals {
    t: u32,
    ret: u32,
    a: [u32; 3],
    slot_base: u32,
    pc: u32,
    base: u32,
    height: u32,
}

fn locals_for(np: u32, nslots: u32) -> Locals {
    let t = np;
    let ret = np + 1;
    let a = [np + 2, np + 3, np + 4];
    let slot_base = np + 5;
    let pc = np + 5 + nslots;
    Locals { t, ret, a, slot_base, pc, base: pc + 1, height: pc + 2 }
}

// --- memory operand stack (sp = global 0, 8-byte i64 slots) ---

fn push_from(out: &mut Vec<u8>, l: &Locals, emit_val: impl FnOnce(&mut Vec<u8>)) {
    gget(out, 0);
    emit_val(out);
    out.push(OP_I64_STORE);
    memarg(out);
    gget(out, 0);
    i32c(out, 8);
    out.push(OP_I32_ADD);
    gset(out, 0);
    lget(out, l.height);
    i32c(out, 1);
    out.push(OP_I32_ADD);
    lset(out, l.height);
}

fn pop_into(out: &mut Vec<u8>, _l: &Locals, dst: u32) {
    gget(out, 0);
    i32c(out, 8);
    out.push(OP_I32_SUB);
    gset(out, 0);
    gget(out, 0);
    out.push(OP_I64_LOAD);
    memarg(out);
    lset(out, dst);
}

fn adjust_height_down(out: &mut Vec<u8>, l: &Locals) {
    lget(out, l.height);
    i32c(out, 1);
    out.push(OP_I32_SUB);
    lset(out, l.height);
}

fn pop_to(out: &mut Vec<u8>, l: &Locals, dst: u32) {
    pop_into(out, l, dst);
    adjust_height_down(out, l);
}

/// pop a value and leave it on wasm's operand stack
fn pop_leave(out: &mut Vec<u8>, l: &Locals) {
    gget(out, 0);
    i32c(out, 8);
    out.push(OP_I32_SUB);
    gset(out, 0);
    gget(out, 0);
    out.push(OP_I64_LOAD);
    memarg(out);
    adjust_height_down(out, l);
}

/// peek TOS into local `dst` (no pop)
fn peek_to(out: &mut Vec<u8>, l: &Locals, dst: u32) {
    gget(out, 0);
    i32c(out, 8);
    out.push(OP_I32_SUB);
    out.push(OP_I64_LOAD);
    memarg(out);
    lset(out, dst);
    let _ = l;
}

/// a value is on wasm's stack: store it into local t, then push it onto memory stack
fn store_wasm_result(out: &mut Vec<u8>, l: &Locals) {
    lset(out, l.t);
    push_from(out, l, |o| lget(o, l.t));
}

fn set_pc_and_loop(out: &mut Vec<u8>, l: &Locals, pc: u32, loop_depth: u32) {
    i32c(out, pc as i32);
    lset(out, l.pc);
    out.push(OP_BR);
    uleb(out, loop_depth as u64);
}

fn emit_return(out: &mut Vec<u8>, l: &Locals) {
    // if height == 0 { ret = 0 } else { ret = pop() }
    lget(out, l.height);
    out.push(OP_I32_EQZ);
    out.push(OP_IF);
    out.push(BLOCK_EMPTY);
    i64c(out, 0);
    lset(out, l.ret);
    out.push(OP_ELSE);
    pop_to(out, l, l.ret);
    out.push(OP_END);
    lget(out, l.base);
    gset(out, 0); // restore sp
    lget(out, l.ret);
    out.push(OP_RETURN);
}

fn compile_func(func: &Func) -> Result<Vec<u8>, String> {
    let np = func.nparams as u32;
    if np > 3 {
        return Err(alloc::format!("wasm backend: function '{}' has >3 params", func.name));
    }
    let code = &func.code;
    let n = code.len();

    let mut nslots: u32 = 0;
    for ins in code {
        if let Instr::Stash(s) | Instr::Load(s) = ins {
            let s = *s as u32 + 1;
            if s > nslots {
                nslots = s;
            }
        }
    }
    let l = locals_for(np, nslots);

    let mut body: Vec<u8> = Vec::new();

    // local declarations: (5 + nslots) i64, then 3 i32
    {
        let i64_count = 5 + nslots;
        uleb(&mut body, 2); // two groups
        uleb(&mut body, i64_count as u64);
        body.push(T_I64);
        uleb(&mut body, 3);
        body.push(T_I32);
    }

    // frame base = sp
    gget(&mut body, 0);
    lset(&mut body, l.base);

    // copy incoming params into their IR slot locals
    for i in 0..np {
        lget(&mut body, i);
        lset(&mut body, l.slot_base + i);
    }

    if n == 0 {
        emit_return(&mut body, &l);
        body.push(OP_END);
        return Ok(finish(body));
    }

    // block $exit ; loop $dispatch ; block b_0 .. block b_{n-1}
    body.push(OP_BLOCK);
    body.push(BLOCK_EMPTY);
    body.push(OP_LOOP);
    body.push(BLOCK_EMPTY);
    for _ in 0..n {
        body.push(OP_BLOCK);
        body.push(BLOCK_EMPTY);
    }
    // br_table on pc -> label for pc=k is depth (n-1-k) (b_k is the (n-1-k)-th
    // innermost block); out-of-range default -> exit (depth n+1)
    lget(&mut body, l.pc);
    body.push(OP_BR_TABLE);
    uleb(&mut body, n as u64);
    for k in 0..n as u64 {
        uleb(&mut body, (n as u64) - 1 - k);
    }
    uleb(&mut body, (n as u64) + 1);

    // Innermost block is b_{n-1}: close it, emit code_{n-1}, branch back; then
    // close b_{n-2}, emit code_{n-2}, ... down to b_0 / code_0.
    for i in (0..n).rev() {
        body.push(OP_END); // close b_i (innermost first)
        emit_instr(&mut body, &l, &code[i], i as u32, i as u32)?;
    }
    body.push(OP_END); // end loop
    body.push(OP_END); // end exit

    // out-of-range fallback
    lget(&mut body, l.base);
    gset(&mut body, 0);
    i64c(&mut body, 0);
    body.push(OP_RETURN);
    body.push(OP_END); // terminate the function body

    Ok(finish(body))
}

fn finish(body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    uleb(&mut out, body.len() as u64);
    out.extend_from_slice(&body);
    out
}

fn emit_instr(
    out: &mut Vec<u8>,
    l: &Locals,
    instr: &Instr,
    pc: u32,
    loop_depth: u32,
) -> Result<(), String> {
    let next = pc + 1;
    match instr {
        Instr::PushInt(v) => {
            let v = *v;
            push_from(out, l, |o| i64c(o, v));
        }
        Instr::PushBool(b) => {
            let v = if *b { 1 } else { 0 };
            push_from(out, l, |o| i64c(o, v));
        }
        Instr::Pop => {
            pop_leave(out, l);
            out.push(OP_DROP);
        }
        Instr::Dup => {
            peek_to(out, l, l.t);
            push_from(out, l, |o| lget(o, l.t));
        }
        Instr::Stash(slot) => {
            peek_to(out, l, l.slot_base + *slot as u32);
        }
        Instr::Load(slot) => {
            let s = l.slot_base + *slot as u32;
            push_from(out, l, |o| lget(o, s));
        }
        Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
            pop_to(out, l, l.t); // b
            pop_leave(out, l); // a on wasm stack
            lget(out, l.t); // -> [a, b]
            out.push(match instr {
                Instr::Add => OP_I64_ADD,
                Instr::Sub => OP_I64_SUB,
                Instr::Mul => OP_I64_MUL,
                Instr::Div => OP_I64_DIV_S,
                _ => OP_I64_REM_S,
            });
            store_wasm_result(out, l);
        }
        Instr::Neg => {
            pop_to(out, l, l.t);
            i64c(out, 0);
            lget(out, l.t);
            out.push(OP_I64_SUB); // 0 - x
            store_wasm_result(out, l);
        }
        Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
            pop_to(out, l, l.t);
            pop_leave(out, l);
            lget(out, l.t);
            out.push(match instr {
                Instr::Eq => OP_I64_EQ,
                Instr::Ne => OP_I64_NE,
                Instr::Lt => OP_I64_LT_S,
                Instr::Gt => OP_I64_GT_S,
                Instr::Le => OP_I64_LE_S,
                _ => OP_I64_GE_S,
            });
            out.push(OP_I64_EXTEND_I32_U);
            store_wasm_result(out, l);
        }
        Instr::And | Instr::Or => {
            pop_to(out, l, l.t); // b
            pop_leave(out, l); // a
            i64c(out, 0);
            out.push(OP_I64_NE); // a != 0
            lget(out, l.t);
            i64c(out, 0);
            out.push(OP_I64_NE); // b != 0
            out.push(if matches!(instr, Instr::And) { OP_I32_AND } else { OP_I32_OR });
            out.push(OP_I64_EXTEND_I32_U);
            store_wasm_result(out, l);
        }
        Instr::Not => {
            pop_leave(out, l);
            out.push(OP_I64_EQZ);
            out.push(OP_I64_EXTEND_I32_U);
            store_wasm_result(out, l);
        }
        Instr::Jmp(t) => {
            set_pc_and_loop(out, l, *t, loop_depth);
            return Ok(());
        }
        Instr::Jz(t) => {
            pop_to(out, l, l.t);
            i32c(out, *t as i32);
            i32c(out, next as i32);
            lget(out, l.t);
            out.push(OP_I64_EQZ); // 1 if cond == 0
            out.push(OP_SELECT); // -> t if cond==0 else next
            lset(out, l.pc);
            out.push(OP_BR);
            uleb(out, loop_depth as u64);
            return Ok(());
        }
        Instr::Jnz(t) => {
            pop_to(out, l, l.t);
            i32c(out, *t as i32);
            i32c(out, next as i32);
            lget(out, l.t);
            out.push(OP_I64_EQZ);
            out.push(OP_I32_EQZ); // 1 if truthy
            out.push(OP_SELECT);
            lset(out, l.pc);
            out.push(OP_BR);
            uleb(out, loop_depth as u64);
            return Ok(());
        }
        Instr::Call(target, argc) => {
            let k = *argc as u32;
            if k > 3 {
                return Err("wasm backend: call with >3 args".into());
            }
            for j in (0..k).rev() {
                pop_to(out, l, l.a[j as usize]);
            }
            for j in 0..k {
                lget(out, l.a[j as usize]);
            }
            out.push(OP_CALL);
            uleb(out, (1 + *target as u32) as u64); // import env.print = 0; funcs start at 1
            store_wasm_result(out, l);
        }
        Instr::Print => {
            pop_leave(out, l);
            out.push(OP_CALL);
            uleb(out, 0); // env.print(i64)
        }
        Instr::Return | Instr::Halt => {
            emit_return(out, l);
            return Ok(());
        }
        other => {
            return Err(alloc::format!("wasm backend: unsupported instruction {:?}", other));
        }
    }
    set_pc_and_loop(out, l, next, loop_depth);
    Ok(())
}

fn wasm_supports(i: &Instr) -> bool {
    matches!(
        i,
        Instr::PushInt(_)
            | Instr::PushBool(_)
            | Instr::Pop
            | Instr::Dup
            | Instr::Stash(_)
            | Instr::Load(_)
            | Instr::Add
            | Instr::Sub
            | Instr::Mul
            | Instr::Div
            | Instr::Mod
            | Instr::Neg
            | Instr::Eq
            | Instr::Ne
            | Instr::Lt
            | Instr::Gt
            | Instr::Le
            | Instr::Ge
            | Instr::And
            | Instr::Or
            | Instr::Not
            | Instr::Jmp(_)
            | Instr::Jz(_)
            | Instr::Jnz(_)
            | Instr::Call(_, _)
            | Instr::Return
            | Instr::Print
            | Instr::Halt
    )
}

impl Backend for WasmBackend {
    fn id(&self) -> &'static str {
        "wasm32"
    }
    fn output(&self) -> Output {
        Output::Wasm
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supports(&self, instr: &Instr) -> bool {
        wasm_supports(instr)
    }
    fn supports_program(&self, p: &Program) -> bool {
        !p.funcs.is_empty()
            && p.funcs
                .iter()
                .all(|f| f.nparams <= 3 && f.code.iter().all(wasm_supports))
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        if program.funcs.is_empty() {
            return Err("wasm backend: empty program".into());
        }
        build_module(program)
    }
}

fn build_module(program: &Program) -> Result<Vec<u8>, String> {
    let funcs = &program.funcs;

    // type section: type0 = (i64)->()  (env.print); type(1+np) = (i64^np)->i64
    let mut types: Vec<u8> = Vec::new();
    uleb(&mut types, 5);
    types.push(0x60);
    uleb(&mut types, 1);
    types.push(T_I64);
    uleb(&mut types, 0);
    for np in 0..=3u64 {
        types.push(0x60);
        uleb(&mut types, np);
        for _ in 0..np {
            types.push(T_I64);
        }
        uleb(&mut types, 1);
        types.push(T_I64);
    }

    // import section: env.print
    let mut imports: Vec<u8> = Vec::new();
    uleb(&mut imports, 1);
    let m = b"env";
    uleb(&mut imports, m.len() as u64);
    imports.extend_from_slice(m);
    let f = b"print";
    uleb(&mut imports, f.len() as u64);
    imports.extend_from_slice(f);
    imports.push(0x00);
    uleb(&mut imports, 0);

    // function section
    let mut funct: Vec<u8> = Vec::new();
    uleb(&mut funct, funcs.len() as u64);
    for fu in funcs {
        if fu.nparams > 3 {
            return Err(alloc::format!("wasm backend: '{}' has >3 params", fu.name));
        }
        uleb(&mut funct, (1 + fu.nparams as u64) as u64);
    }

    // memory section: 1 page min
    let mut mem: Vec<u8> = Vec::new();
    uleb(&mut mem, 1);
    mem.push(0x00);
    uleb(&mut mem, 1);

    // global section: sp (i32 mutable) = 0
    let mut glob: Vec<u8> = Vec::new();
    uleb(&mut glob, 1);
    glob.push(T_I32);
    glob.push(0x01);
    i32c(&mut glob, 0);
    glob.push(OP_END);

    // export section: "main" -> func 1 ; "memory" -> mem 0
    let mut exp: Vec<u8> = Vec::new();
    uleb(&mut exp, 2);
    let mn = b"main";
    uleb(&mut exp, mn.len() as u64);
    exp.extend_from_slice(mn);
    exp.push(0x00);
    uleb(&mut exp, 1);
    let memn = b"memory";
    uleb(&mut exp, memn.len() as u64);
    exp.extend_from_slice(memn);
    exp.push(0x02);
    uleb(&mut exp, 0);

    // code section
    let mut code_body: Vec<u8> = Vec::new();
    uleb(&mut code_body, funcs.len() as u64);
    for fu in funcs {
        code_body.extend_from_slice(&compile_func(fu)?);
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"\0asm");
    out.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
    section(&mut out, 1, &types);
    section(&mut out, 2, &imports);
    section(&mut out, 3, &funct);
    section(&mut out, 5, &mem);
    section(&mut out, 6, &glob);
    section(&mut out, 7, &exp);
    section(&mut out, 10, &code_body);
    Ok(out)
}
