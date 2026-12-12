//! SSA → WebAssembly backend.
//!
//! The SSA IR is already structured (basic blocks + block parameters), so — unlike the old
//! stack-IR backend which needed a `br_table` dispatch loop — each SSA block maps to a wasm
//! `block`/`loop`, and each virtual register maps to a **wasm local** (registers are dense
//! and SSA, so `Reg` is a local index offset). This is the clean, direct translation:
//!
//!   * `I64/Bool/Str/Copy/Neg/Not/Bin` → local ops (str is unsupported in the subset).
//!   * block parameters → the first locals of a flattened block; a `Jmp`/`Br` sets the
//!     target's parameter locals before branching (phi resolution).
//!   * `Br` → `if`/`else` … but we lower control flow with a per-block `loop`+`br` dispatch
//!     that is *structured by block id* (no pc guessing — the SSA blocks are the structure).
//!
//! Supported subset: integers, bools, local regs, arithmetic/logic/compare, `Call`,
//! `Print` (host import), `Ret`/`Halt`, **ref cells** (RefNew/RefGet/RefSet) and **records**
//! (NewRec/FieldGet/FieldSet) via linear memory + a bump allocator (global 0 = stack pointer),
//! and **closures** (MakeClosure/CallInd/CallInd2/Apply) via static-closure-target dispatch: the
//! closure's captured values are passed as leading arguments to a direct `call` to the lifted
//! lambda. Strings/builtins/collections/coroutines remain outside the wasm subset (interpreter).

use crate::ssa::{BinOp, Block, Func, Inst, Program, Reg, Term, Ty};
use alloc::string::String;
use alloc::vec::Vec;

pub struct SsaWasmBackend;

const T_I64: u8 = 0x7e;
const T_I32: u8 = 0x7f;

const OP_BLOCK: u8 = 0x02;
const OP_LOOP: u8 = 0x03;
const OP_IF: u8 = 0x04;
const OP_ELSE: u8 = 0x05;
const OP_END: u8 = 0x0b;
const OP_BR: u8 = 0x0c;
const OP_BR_IF: u8 = 0x0d;
const OP_BR_TABLE: u8 = 0x0e;
const OP_RETURN: u8 = 0x0f;
const OP_CALL: u8 = 0x10;
const OP_DROP: u8 = 0x1a;
const OP_LOCAL_GET: u8 = 0x20;
const OP_LOCAL_SET: u8 = 0x21;
const OP_I64_CONST: u8 = 0x42;
const OP_I32_CONST: u8 = 0x41;
const OP_I32_EQZ: u8 = 0x45;
const OP_I32_ADD: u8 = 0x6a;
const OP_I32_SUB: u8 = 0x6b;
const OP_I32_AND: u8 = 0x71;
const OP_I32_OR: u8 = 0x72;
const OP_I64_ADD: u8 = 0x7c;
const OP_I32_LOAD: u8 = 0x28;
const OP_I64_LOAD: u8 = 0x29;
const OP_I64_STORE: u8 = 0x37;
const OP_GLOBAL_GET: u8 = 0x23;
const OP_GLOBAL_SET: u8 = 0x24;
const OP_I32_WRAP_I64: u8 = 0xa7;
const OP_I64_EXTEND_I32_U: u8 = 0xad;
const OP_I64_SUB: u8 = 0x7d;
const OP_I64_MUL: u8 = 0x7e;
const OP_I64_DIV_S: u8 = 0x7f;
const OP_I64_REM_S: u8 = 0x81;
const OP_I64_EQZ: u8 = 0x50;
const OP_I64_EQ: u8 = 0x51;
const OP_I64_NE: u8 = 0x52;
const OP_I64_LT_S: u8 = 0x53;
const OP_I64_GT_S: u8 = 0x55;
const OP_I64_LE_S: u8 = 0x57;
const OP_I64_GE_S: u8 = 0x59;
const OP_I64_AND: u8 = 0x83;
const OP_I64_OR: u8 = 0x84;
const OP_I64_SHL: u8 = 0x86;
const OP_I64_SHR_U: u8 = 0x88;
const OP_I32_LOAD8_U: u8 = 0x2d;
const OP_I64_STORE8: u8 = 0x3c;
const OP_I32_STORE8: u8 = 0x3a;
const OP_I32_EQ: u8 = 0x46;
const OP_I32_LT_U: u8 = 0x49;
const OP_I32_NE: u8 = 0x47;
const OP_I32_LE_S: u8 = 0x4c;
const OP_I32_GE_S: u8 = 0x4e;
const BLOCK_EMPTY: u8 = 0x40;

/// Fixed generator scratch area in linear memory: [count@G][cursor@G+8][values from G+16].
/// Chosen high enough to stay clear of the bump allocator's low addresses and the 1 MiB memory.
const GEN_SCRATCH: i32 = 0x10000;
/// Scratch cells for dict lookup/set (results, loop cursor, hit flag). Kept clear of GEN_SCRATCH.
const DICT_SCRATCH: i32 = 0x20000;
/// Per-instance generator active-pointer stack: [count@GA][ptrs from GA+8]. Lets nested generators
/// target their own block (the shared GEN_SCRATCH would clobber). Blocks come from the bump heap.
const GEN_ACTIVE: i32 = 0x40000;
const GEN_BLOCK_WORDS: i64 = 1024; // values per generator instance (plus count/cursor words)

fn uleb(o: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 { b |= 0x80; }
        o.push(b);
        if v == 0 { break; }
    }
}
fn sleb(o: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        let sign = byte & 0x40 != 0;
        let done = (v == 0 && !sign) || (v == -1 && sign);
        o.push(if done { byte } else { byte | 0x80 });
        if done { break; }
    }
}
fn section(o: &mut Vec<u8>, id: u8, body: &[u8]) {
    o.push(id);
    uleb(o, body.len() as u64);
    o.extend_from_slice(body);
}
fn lget(o: &mut Vec<u8>, i: u32) { o.push(OP_LOCAL_GET); uleb(o, i as u64); }
fn lset(o: &mut Vec<u8>, i: u32) { o.push(OP_LOCAL_SET); uleb(o, i as u64); }
fn i32c(o: &mut Vec<u8>, v: i32) { o.push(OP_I32_CONST); sleb(o, v as i64); }
fn i64c(o: &mut Vec<u8>, v: i64) { o.push(OP_I64_CONST); sleb(o, v); }

/// Local index layout: **register id == local index**. The entry block's parameters are
/// registers 0..nparams-1, which coincide exactly with wasm's parameter locals 0..nparams-1;
/// the remaining registers get declared locals nparams..nregs-1. `pc`/`ret` are appended.
struct Layout<'a> {
    pc: u32,
    ret: u32,
    /// Global record field layout: field name -> slot index (8 bytes each).
    field_index: &'a alloc::collections::BTreeMap<String, u32>,
    /// Total number of distinct fields (record size = nfields * 8); records allocate this much.
    nfields: u32,
    /// Registers that statically hold a list value (for Bin(Add)->concat detection).
    list_set: &'a alloc::collections::BTreeSet<u32>,
    /// Registers that statically hold a dict value (for DictGet/DictSet dispatch).
    dict_set: &'a alloc::collections::BTreeSet<u32>,
    /// String literal -> (data offset, byte length) in the module's data segment.
    strings: &'a alloc::collections::BTreeMap<String, (u32, u32)>,
    /// Registers statically holding a packed string (ptr<<32 | len).
    str_set: &'a alloc::collections::BTreeSet<u32>,
    /// Number of imported functions; defined-function call targets are `func_base + fidx`.
    func_base: u32,
}


/// Registers that statically hold a LIST value: fixpoint over NewList/Concat (define), Copy/Jmp/Br
/// (propagate), and operands of Len/ListGet/DictGet/Append (are lists). Mirrors native list_regs.
fn wasm_list_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{CollOp, Inst, Term};
    let mut is_list: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: Vec<u32> = Vec::new();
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
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_list.contains(a){ seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_list.contains(a){ seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_list.contains(a){ seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_list.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_list
}


/// Emit `r = a ++ b` for lists (bump-allocated fixed-capacity block). Copies a then b element-wise.
fn emit_concat_wasm(out: &mut Vec<u8>, l: &Layout, r: Reg, a: Reg, b: Reg) {
    const CAP: i64 = 4096;
    let size = ((CAP + 2) * 8) as i32;
    // base in r
    out.push(OP_GLOBAL_GET); uleb(out, 0); out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, r));
    // cap = CAP at base+8
    lget(out, lreg(l, r)); out.push(OP_I32_WRAP_I64); i64c(out, CAP); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 8);
    // len(base) = len(a) + len(b)
    lget(out, lreg(l, r)); out.push(OP_I32_WRAP_I64);
    lget(out, lreg(l, a)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    lget(out, lreg(l, b)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
    // copy a at dst offset 0
    i64c(out, 0); lset(out, l.ret);
    emit_copy_list_wasm(out, l, r, a);
    // copy b at dst offset len(a)
    lget(out, lreg(l, a)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    lset(out, l.ret);
    emit_copy_list_wasm(out, l, r, b);
    // sp += size
    out.push(OP_GLOBAL_GET); uleb(out, 0); out.push(OP_I32_CONST); sleb(out, size as i64); out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out, 0);
}

/// Copy element-wise: for i in 0..len(src): dst[16 + 8*(start+i)] = src[16 + 8*i], where `start` is
/// the i64 value in the `ret` local. Uses the `pc` i32 local as the loop index (safe: the enclosing
/// block's terminator rewrites pc afterwards).
fn emit_copy_list_wasm(out: &mut Vec<u8>, l: &Layout, dst: Reg, src: Reg) {
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY);   // exit
    out.push(OP_LOOP); out.push(BLOCK_EMPTY);    // header
    // if i >= len(src) break
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
    lget(out, lreg(l, src)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    out.push(OP_I64_GE_S);
    out.push(OP_BR_IF); uleb(out, 1);
    // addr_d = dst + 16 + 8*(start + i)
    lget(out, lreg(l, dst)); out.push(OP_I32_WRAP_I64);
    lget(out, l.ret);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U); out.push(OP_I64_ADD);
    i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD);
    out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
    // value = src[16 + 8*i]
    lget(out, lreg(l, src)); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U); i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD);
    out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
    out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
    // i++
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out, 1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out, 0);
    out.push(OP_END); // end loop
    out.push(OP_END); // end block
}

/// Registers holding a DICT value: NewDict defines; Copy/Jmp/Br propagate; DictSet returns its dict.
fn wasm_dict_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{CollOp, Inst, Term};
    let mut is_dict: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: Vec<u32> = Vec::new();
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
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_dict.contains(a){ seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_dict.contains(a){ seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_dict.contains(a){ seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_dict.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_dict
}

/// Store reg `valreg` to absolute memory `addr`.
fn store_cell(out: &mut Vec<u8>, l: &Layout, addr: i32, valreg: Reg) {
    i32c(out, addr); lget(out, lreg(l, valreg)); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
}
fn load_cell_into(out: &mut Vec<u8>, l: &Layout, addr: i32, dst: Reg) {
    i32c(out, addr); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0); lset(out, lreg(l, dst));
}
/// Push address = dict + 16 + i*16 + field_off (i in pc local). Leaves an i32 address on the stack.
fn push_entry_addr(out: &mut Vec<u8>, l: &Layout, dict: Reg, field_off: i64) {
    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U); i64c(out, 16); out.push(OP_I64_MUL);
    i64c(out, 16 + field_off); out.push(OP_I64_ADD);
    out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
}

/// Linear-scan dict lookup: dst = value for key, else dflt. Result held in DICT_SCRATCH.
fn emit_dict_lookup_wasm(out: &mut Vec<u8>, l: &Layout, dict: Reg, key: Reg, dflt: Reg, dst: Reg) {
    store_cell(out, l, DICT_SCRATCH, dflt);
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY);
    out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out, 1);
    push_entry_addr(out, l, dict, 0);
    out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    lget(out, lreg(l, key)); out.push(OP_I64_EQ);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
    i32c(out, DICT_SCRATCH as i32); push_entry_addr(out, l, dict, 8); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
    out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
    out.push(OP_END);
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out, 1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out, 0);
    out.push(OP_END); out.push(OP_END);
    load_cell_into(out, l, DICT_SCRATCH, dst);
}

/// Registers statically holding a STRING (packed ptr<<32|len): Str defines; Copy/Jmp/Br propagate;
/// Bin(Add) of two strings yields a string.

fn wasm_str_list_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{Inst, Term};
    let mut is_ls: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: Vec<u32> = Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::Builtin(r, crate::ir::B::Split, _) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_ls.contains(a) { seeds.push(*r); },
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

fn wasm_str_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{CollOp, Inst, Term};
    let str_lists = wasm_str_list_regs(f);
    let mut is_str: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: Vec<u32> = Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::Str(r, _) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_str.contains(a) { seeds.push(*r); },
                    Inst::CollOp(r, CollOp::ListGet, a) | Inst::CollOp(r, CollOp::DictGet, a) => { if let Some(x)=a.first() { if str_lists.contains(x) { seeds.push(*r); } } }
                    Inst::Bin(r, BinOp::Add, a, b2) => if is_str.contains(a) && is_str.contains(b2) { seeds.push(*r); },
                    Inst::CollOp(r, CollOp::Slice, a) => if let Some(x) = a.first() { if is_str.contains(x) { seeds.push(*r); } },
                    Inst::Builtin(r, crate::ir::B::Upper | crate::ir::B::Lower | crate::ir::B::Strip | crate::ir::B::Replace, a) => if let Some(x) = a.first() { if is_str.contains(x) { seeds.push(*r); } },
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



/// Unpack a packed string (in reg `sr`) into DICT_SCRATCH cells: ptr at `poff`, len at `poff+8`.
fn unpack_str(out: &mut Vec<u8>, l: &Layout, sr: Reg, poff: i32) {
    // ptr
    i32c(out, (DICT_SCRATCH+poff) as i32);
    lget(out, lreg(l, sr)); i64c(out, 32); out.push(OP_I64_SHR_U);
    out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // len
    i32c(out, (DICT_SCRATCH+poff+8) as i32);
    lget(out, lreg(l, sr)); i64c(out, 0xffff_ffff); out.push(OP_I64_AND);
    out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
}

/// Emit `dst = uppercase/lowercase(s)` on a packed string: copy bytes into a fresh buffer, mapping
/// ASCII a-z<->A-Z. Scratch: +0 ptr, +8 len, +16 out(sp).
fn emit_str_case(out: &mut Vec<u8>, l: &Layout, sr: Reg, dst: Reg, upper: bool) {
    unpack_str(out, l, sr, 0);
    i32c(out, (DICT_SCRATCH+16) as i32);
    out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U);
    out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // dst byte addr = out + i
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD);
    // mapped value via if returning i32
    if upper {
        push_char(out, l); i32c(out, 97); out.push(OP_I32_GE_S);
        push_char(out, l); i32c(out, 122); out.push(OP_I32_LE_S);
        out.push(OP_I32_AND);
        out.push(OP_IF); out.push(T_I32);
          push_char(out, l); i32c(out, 32); out.push(OP_I32_SUB);
        out.push(OP_ELSE); push_char(out, l); out.push(OP_END);
    } else {
        push_char(out, l); i32c(out, 65); out.push(OP_I32_GE_S);
        push_char(out, l); i32c(out, 90); out.push(OP_I32_LE_S);
        out.push(OP_I32_AND);
        out.push(OP_IF); out.push(T_I32);
          push_char(out, l); i32c(out, 32); out.push(OP_I32_ADD);
        out.push(OP_ELSE); push_char(out, l); out.push(OP_END);
    }
    out.push(OP_I32_STORE8); uleb(out,0); uleb(out,0);
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out,1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // result = (out<<32)|len
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 32); out.push(OP_I64_SHL);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_OR);
    lset(out, lreg(l, dst));
    out.push(OP_GLOBAL_GET); uleb(out,0);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out,0);
}

/// Emit `dst = split(hay, sep)` -> a list [str] (each part a fresh packed string). An empty sep
/// returns a single-element list with hay. Scratch: +0 hay_ptr,+8 hay_len,+16 sep_ptr,+24 sep_len,
/// +32 i (cursor),+40 seg_start,+48 list base (i64),+56 list len.
fn emit_str_split(out: &mut Vec<u8>, l: &Layout, hay: Reg, sep: Reg, dst: Reg) {
    unpack_str(out, l, hay, 0);
    unpack_str(out, l, sep, 16);
    // list = NewList [] (fixed CAP); use the same layout as CollOp::NewList.
    const CAP: i32 = 4096;
    out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, dst)); // base
    // len=0 @0
    lget(out, lreg(l, dst)); out.push(OP_I32_WRAP_I64); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // cap @8
    lget(out, lreg(l, dst)); out.push(OP_I32_WRAP_I64); i64c(out, CAP as i64); out.push(OP_I64_STORE); uleb(out,3); uleb(out,8);
    // advance sp by (CAP+2)*8
    out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I32_CONST); sleb(out, ((CAP+2)*8) as i64); out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out,0);
    // i = 0 ; seg_start = 0
    i32c(out, (DICT_SCRATCH+32) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+40) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // loop i in 0..=hay_len
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    // if i > hay_len break
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GT_S); out.push(OP_BR_IF); uleb(out,1);
    // is_sep = (i < hay_len) && match(hay[i..i+sep_len) == sep)   -> store flag at +64
    i32c(out, (DICT_SCRATCH+64) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // if i < hay_len:
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_LT_S);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      // check i+sep_len <= hay_len
      i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
      i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_ADD);
      i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
      out.push(OP_I64_LE_S);
      out.push(OP_IF); out.push(BLOCK_EMPTY);
        // match bytes j in 0..sep_len (flag starts 1)
        i32c(out, (DICT_SCRATCH+64) as i32); i64c(out, 1); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
        i32c(out, 0); lset(out, l.pc);
        out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
          lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
          i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
          out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
          // if flag==0 break
          i32c(out, (DICT_SCRATCH+64) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_EQ);
          out.push(OP_BR_IF); uleb(out,1);
          // hay[i+j] vs sep[j]
          i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
          i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
          lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
          i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
          lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
          out.push(OP_I32_NE);
          out.push(OP_IF); out.push(BLOCK_EMPTY);
            i32c(out, (DICT_SCRATCH+64) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
          out.push(OP_END);
          lget(out, l.pc); out.push(OP_I32_CONST); sleb(out,1); out.push(OP_I32_ADD); lset(out, l.pc);
          out.push(OP_BR); uleb(out,0);
        out.push(OP_END); out.push(OP_END);
      out.push(OP_END);
    out.push(OP_END);
    // if is_sep (flag) OR (i == hay_len): push substring [seg_start, i) and, if sep, set seg_start=i+sep_len
    // branch: push_part when (flag!=0) || (i==hay_len)
    i32c(out, (DICT_SCRATCH+64) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_NE);
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_EQ);
    out.push(OP_I32_OR);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      // part = packed(ptr=hay_ptr+seg_start, len=i-seg_start) ; append to list
      emit_split_push(out, l, dst);
      // if flag!=0: seg_start = i + sep_len
      i32c(out, (DICT_SCRATCH+64) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_NE);
      out.push(OP_IF); out.push(BLOCK_EMPTY);
        i32c(out, (DICT_SCRATCH+40) as i32);
        i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_ADD);
        out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
      out.push(OP_END);
    out.push(OP_END);
    // i++
    i32c(out, (DICT_SCRATCH+32) as i32); i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // dst already holds the list base reg.
}

/// Append the packed substring hay[seg_start .. i) to list `listreg`. Scratch: +0 hay_ptr, +32 i,
/// +40 seg_start, +48 list base, +56 list len.
fn emit_split_push(out: &mut Vec<u8>, l: &Layout, listreg: Reg) {
    // part_ptr = hay_ptr + seg_start ; part_len = i - seg_start
    // packed = (part_ptr<<32) | part_len
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_ADD); // part_ptr
    i64c(out, 32); out.push(OP_I64_SHL);
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_SUB); out.push(OP_I64_OR); // packed part
    lset(out, l.ret);  // temp in ret (i64)
    // append packed at list[len]; len++
    // addr = list + 16 + len*8
    lget(out, lreg(l, listreg)); out.push(OP_I32_WRAP_I64);
    lget(out, lreg(l, listreg)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // len
    i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
    lget(out, l.ret); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // len++
    lget(out, lreg(l, listreg)); out.push(OP_I32_WRAP_I64);
    lget(out, lreg(l, listreg)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
}


/// Emit `dst = replace(hay, from, to)`: copy hay into a fresh buffer, replacing each non-overlapping
/// occurrence of `from` with `to`. Scratch: +0 hay_ptr,+8 hay_len,+16 from_ptr,+24 from_len,
/// +32 to_ptr,+40 to_len,+48 out(sp),+56 i.
fn emit_str_replace(out: &mut Vec<u8>, l: &Layout, hay: Reg, from: Reg, to: Reg, dst: Reg) {
    unpack_str(out, l, hay, 0);
    unpack_str(out, l, from, 16);
    unpack_str(out, l, to, 32);
    // out = sp ; start = sp (saved at +72)
    i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+72) as i32); out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // i = 0
    i32c(out, (DICT_SCRATCH+56) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    // if i >= hay_len break
    i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // does hay[i..i+from_len) == from? -> match at +64
    // if i+from_len > hay_len -> no match
    i32c(out, (DICT_SCRATCH+64) as i32); i64c(out, 1); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_ADD);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GT_S);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      i32c(out, (DICT_SCRATCH+64) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_END);
    // check bytes for j in 0..from_len if match still 1
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
      // if j>=from_len break
      lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
      i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
      out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
      // if match==0 break
      i32c(out, (DICT_SCRATCH+64) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_EQ);
      out.push(OP_BR_IF); uleb(out,1);
      // if hay[i+j] != from[j] match=0
      i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
      i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
      out.push(OP_I32_NE);
      out.push(OP_IF); out.push(BLOCK_EMPTY);
        i32c(out, (DICT_SCRATCH+64) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
      out.push(OP_END);
      lget(out, l.pc); out.push(OP_I32_CONST); sleb(out,1); out.push(OP_I32_ADD); lset(out, l.pc);
      out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // if match: copy `to` into out, i += from_len ; else: copy hay[i] into out, i += 1
    i32c(out, (DICT_SCRATCH+64) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_NE);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      emit_copy_n(out, l, 32, 48, 40);           // copy to[0..to_len] into out (out advances)
      // i += from_len
      i32c(out, (DICT_SCRATCH+56) as i32); i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
      i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_ELSE);
      // copy hay[i] (single byte) into out
      i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
      out.push(OP_I32_STORE8); uleb(out,0); uleb(out,0);
      // out += 1
      i32c(out, (DICT_SCRATCH+48) as i32); i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
      // i += 1
      i32c(out, (DICT_SCRATCH+56) as i32); i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_END);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // result = (start<<32) | (out_cur - start) ; sp = out_cur
    i32c(out, (DICT_SCRATCH+72) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 32); out.push(OP_I64_SHL);
    i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+72) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_SUB); out.push(OP_I64_OR); lset(out, lreg(l, dst));
    // sp = out_cur
    i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    out.push(OP_GLOBAL_SET); uleb(out,0);
}

/// Copy `len` bytes from src(ptr@ptr_off,len@len_off) into out(dst@dst_off), advancing dst.
fn emit_copy_n(out: &mut Vec<u8>, l: &Layout, ptr_off: i32, dst_off: i32, len_off: i32) {
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
    i32c(out, (DICT_SCRATCH+len_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // dst byte = out(ptr@dst_off) + j
    i32c(out, (DICT_SCRATCH+dst_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD);
    // value = load8u(src + j)
    i32c(out, (DICT_SCRATCH+ptr_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
    out.push(OP_I32_STORE8); uleb(out,0); uleb(out,0);
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out,1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // advance dst += len
    i32c(out, (DICT_SCRATCH+dst_off) as i32); i32c(out, (DICT_SCRATCH+dst_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+len_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
}


/// Emit `dst = find(hay, needle)` -> index of first occurrence (i64) or -1. Naive O(n*m) search.
/// Scratch: +0 hay_ptr, +8 hay_len, +16 nee_ptr, +24 nee_len, +32 i, +40 result.
fn emit_str_find(out: &mut Vec<u8>, l: &Layout, hay: Reg, nee: Reg, dst: Reg) {
    unpack_str(out, l, hay, 0);
    unpack_str(out, l, nee, 16);
    // result = -1
    i32c(out, (DICT_SCRATCH+40) as i32); i64c(out, -1); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // i = 0
    i32c(out, (DICT_SCRATCH+32) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    // if i + nee_len > hay_len break
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_ADD);
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GT_S); out.push(OP_BR_IF); uleb(out,1);
    // match = 1 (i64); j = 0 (use l.pc i32 as j)
    // We compute match inline: for j in 0..nee_len: hay[i+j]==nee[j]?
    // Store match at +48
    i32c(out, (DICT_SCRATCH+48) as i32); i64c(out, 1); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, 0); lset(out, l.pc);       // j=0
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    // if j >= nee_len break
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // if hay[i+j] != nee[j] { match=0; break }
    // hay byte: ptr_hay + (i + j)
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0); // haych (i32)
    // nee byte
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0); // neech (i32)
    out.push(OP_I32_NE);  // differ -> i32
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      i32c(out, (DICT_SCRATCH+48) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
      out.push(OP_BR); uleb(out, 2); // break inner loop (block=2)
    out.push(OP_END);
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out,1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // if match { result=i; break outer }  (match is i64 0/1 -> compare to 0 for i32 cond)
    i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_NE);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      i32c(out, (DICT_SCRATCH+40) as i32); i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
      out.push(OP_BR); uleb(out, 2); // break outer loop (block=2)
    out.push(OP_END);
    // i++
    i32c(out, (DICT_SCRATCH+32) as i32); i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); lset(out, lreg(l, dst));
}


/// Push load8u(ptr + pc) as i32 on the stack.
fn push_char(out: &mut Vec<u8>, l: &Layout) {
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
}

/// Emit `dst = trim(s)`: strip leading/trailing ASCII whitespace (9,10,13,32) and copy the middle.
/// Scratch: +0 ptr, +8 len, +16 lo, +24 hi, +32 out(sp), +40 i.
fn emit_str_trim(out: &mut Vec<u8>, l: &Layout, sr: Reg, dst: Reg) {
    unpack_str(out, l, sr, 0);
    i32c(out, (DICT_SCRATCH+16) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // leading: while lo<hi && isws(ptr+lo) { lo++ }
    i32c(out, (DICT_SCRATCH+40) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0); // reuse +40 as loop flag? no
    emit_trim_advance(out, l, true);
    emit_trim_advance(out, l, false);
    // out = sp
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // i = lo (at +40)
    i32c(out, (DICT_SCRATCH+40) as i32); i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // dst addr = out + (i-lo)
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    out.push(OP_I32_SUB); out.push(OP_I32_ADD);
    // value = load8u(ptr + i)
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
    out.push(OP_I32_STORE8); uleb(out,0); uleb(out,0);
    i32c(out, (DICT_SCRATCH+40) as i32); i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // result = (out<<32)|(hi-lo)
    i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 32); out.push(OP_I64_SHL);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_SUB); out.push(OP_I64_OR); lset(out, lreg(l, dst));
    out.push(OP_GLOBAL_GET); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_SUB); out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out,0);
}

/// Advance trimming: leading -> grow lo while ws; trailing -> shrink hi while ws.
fn emit_trim_advance(out: &mut Vec<u8>, l: &Layout, leading: bool) {
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    if leading {
        i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
        push_isws_lo(out, l); out.push(OP_I32_EQZ); out.push(OP_BR_IF); uleb(out,1);
        i32c(out, (DICT_SCRATCH+16) as i32); i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    } else {
        i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        out.push(OP_I64_LE_S); out.push(OP_BR_IF); uleb(out,1);
        push_isws_hi(out, l); out.push(OP_I32_EQZ); out.push(OP_BR_IF); uleb(out,1);
        i32c(out, (DICT_SCRATCH+24) as i32); i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_SUB); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    }
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
}

fn isws_opcodes(out: &mut Vec<u8>) {
    i32c(out, 32); out.push(OP_I32_EQ);
    // caller reloads c; this helper only compares one value; do full in push_isws_*
    out.push(OP_I32_OR);
}
fn push_isws_lo(out: &mut Vec<u8>, l: &Layout) {
    // c = load8u(ptr+lo)
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
    // store c to +56 : addr then value -> but value already on stack. Store into a local first via i64.ret.
    out.push(OP_I64_EXTEND_I32_U); lset(out, l.ret);
    i32c(out, (DICT_SCRATCH+56) as i32); lget(out, l.ret); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    push_isws_c(out);
}
fn push_isws_hi(out: &mut Vec<u8>, l: &Layout) {
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, 1); out.push(OP_I32_SUB); out.push(OP_I32_ADD);
    out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
    out.push(OP_I64_EXTEND_I32_U); lset(out, l.ret);
    i32c(out, (DICT_SCRATCH+56) as i32); lget(out, l.ret); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    push_isws_c(out);
}
/// c(i32) on stack -> ws bool(i32). Saves c to +56 and rechecks 4 whitespace cases.
fn push_isws_c(out: &mut Vec<u8>) {
    // +56 holds c as i64 (low byte meaningful). Compare with 32/9/10/13 via i64.eq -> i32.
    i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 32); out.push(OP_I64_EQ);
    i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 9); out.push(OP_I64_EQ); out.push(OP_I32_OR);
    i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 10); out.push(OP_I64_EQ); out.push(OP_I32_OR);
    i32c(out, (DICT_SCRATCH+56) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 13); out.push(OP_I64_EQ); out.push(OP_I32_OR);
}


/// Lexicographic compare of strings a,b (packed). Stores -1/0/1 at DICT_SCRATCH+RES.
/// Scratch layout: +0 ptr_a, +8 len_a, +16 ptr_b, +24 len_b, +32 result, +40 i.
fn emit_str_cmp(out: &mut Vec<u8>, l: &Layout, a: Reg, b: Reg) {
    const RES: i32 = 32;
    unpack_str(out, l, a, 0);
    unpack_str(out, l, b, 16);
    // result = 0
    i32c(out, (DICT_SCRATCH+RES) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // i = 0
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY);   // exit
    out.push(OP_LOOP); out.push(BLOCK_EMPTY);    // header
    // if i >= min(len_a,len_b) break
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    // min = select(len_a, len_b, len_a<len_b)? use: if len_a<len_b then len_a else len_b
    out.push(OP_I64_LT_S);                    // [len_a<len_b]
    out.push(OP_IF); out.push(T_I64);         // block result i64
      i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_ELSE);
      i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_END);
    // [min] compare i>=min
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U); // i
    // stack: [min, i] -> need i>=min: swap not avail; compute min first then i then ge_s works if order [i, min]
    // reorder: recompute
    out.push(OP_DROP); out.push(OP_DROP);
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);            // i
    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_LT_S); out.push(OP_IF); out.push(T_I64);
      i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_ELSE);
      i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_END);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // ca = load8u(ptr_a+i); cb = load8u(ptr_b+i)
    // stack currently empty
    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64); // ptr_a
    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64); // ptr_b
    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
    // [ca, cb]
    // if ca != cb: set result = ca<cb? -1:1 ; break
    out.push(OP_I32_NE);  // ca!=cb -> i32
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      // differ: compute -1/1 into ret, then store to RES
      i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
      i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
      lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
      out.push(OP_I32_LT_U);
      out.push(OP_IF); out.push(T_I64);
        i64c(out, -1);
      out.push(OP_ELSE);
        i64c(out, 1);
      out.push(OP_END);
      lset(out, l.ret);
      i32c(out, (DICT_SCRATCH+RES) as i32); lget(out, l.ret); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
      out.push(OP_BR); uleb(out, 2);
    out.push(OP_END);
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out, 1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out, 0);
    out.push(OP_END); // loop
    out.push(OP_END); // block
    // if result still 0: compare lengths
    i32c(out, (DICT_SCRATCH+RES) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_EQZ);
    out.push(OP_IF); out.push(BLOCK_EMPTY);
      i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
      i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
      out.push(OP_I64_LT_S); out.push(OP_IF); out.push(T_I64);
        i64c(out, -1);
      out.push(OP_ELSE);
        i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
        out.push(OP_I64_GT_S); out.push(OP_IF); out.push(T_I64);
          i64c(out, 1);
        out.push(OP_ELSE);
          i64c(out, 0);
        out.push(OP_END);
      out.push(OP_END);
      lset(out, l.ret);
      i32c(out, (DICT_SCRATCH+RES) as i32); lget(out, l.ret); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_END);
}

/// Copy bytes: for i in 0..len: dst[i]=src[i]; then bump dst += len. src_ptr at DICT_SCRATCH+src_ptr_off,
/// len at DICT_SCRATCH+len_off, dst ptr at DICT_SCRATCH+40. Uses `pc` as i; byte ops with i32 adds.
fn emit_str_copy(out: &mut Vec<u8>, l: &Layout, src_ptr_off: i32, len_off: i32) {
    i32c(out, 0); lset(out, l.pc);
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY);
    out.push(OP_LOOP); out.push(BLOCK_EMPTY);
    // if i >= len break
    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
    i32c(out, (DICT_SCRATCH+len_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
    // dst_byte = dst + i  (i32)
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD);
    // value = load8u(src + i)  (i32), widen to i64 for the store value
    i32c(out, (DICT_SCRATCH+src_ptr_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    lget(out, l.pc); out.push(OP_I32_ADD);
    out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);   // [dst_byte(i32), value(i32)]
    out.push(OP_I32_STORE8); uleb(out,0); uleb(out,0);    // i32.store8 [addr, value]
    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out, 1); out.push(OP_I32_ADD); lset(out, l.pc);
    out.push(OP_BR); uleb(out,0);
    out.push(OP_END); out.push(OP_END);
    // dst += len
    i32c(out, (DICT_SCRATCH+40) as i32);
    i32c(out, (DICT_SCRATCH+40) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, (DICT_SCRATCH+len_off) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
}

fn compile_func(f: &Func, field_index: &alloc::collections::BTreeMap<String, u32>, nfields: u32, strings: &alloc::collections::BTreeMap<String, (u32, u32)>, func_base: u32) -> Result<Vec<u8>, String> {
    let nparams = f.blocks.get(0).map(|b| b.params.len()).unwrap_or(0) as u32;
    let extra = f.nregs() as u32 - nparams; // non-param registers
    let nb = f.blocks.len() as u32;
    let pc_local = f.nregs() as u32;
    let ret_local = pc_local + 1;
    let list_set = wasm_list_regs(f);
    let dict_set = wasm_dict_regs(f);
    let str_set = wasm_str_regs(f);
    let layout = Layout { pc: pc_local, ret: ret_local, field_index, nfields, list_set: &list_set, dict_set: &dict_set, strings, str_set: &str_set, func_base };
    // Zero/static-target closures: register -> (target func index, captured regs).
    // Pre-scan every block (blocks are emitted in REVERSE order below, so a MakeClosure in an
    // earlier block must be visible when a later-emitted block's CallInd/CallInd2/Apply is compiled).
    let mut clo: alloc::collections::BTreeMap<u32, (u16, Vec<Reg>)> = alloc::collections::BTreeMap::new();
    for b in &f.blocks {
        for ins in &b.insts {
            if let Inst::MakeClosure(r, fidx, caps) = ins {
                clo.insert(*r, (*fidx, caps.clone()));
            }
        }
    }

    let mut body = Vec::new();
    // locals: `extra` i64 (registers nparams..nregs-1), 1 i32 (pc), 1 i64 (ret).
    {
        uleb(&mut body, 3);
        uleb(&mut body, extra as u64);
        body.push(T_I64);
        uleb(&mut body, 1);
        body.push(T_I32);
        uleb(&mut body, 1);
        body.push(T_I64);
    }

    if nb == 0 {
        i64c(&mut body, 0);
        body.push(OP_RETURN);
        body.push(OP_END);
        return Ok(finish(body));
    }

    // Dispatcher structured by block id:
    //   block $exit; loop $dispatch; block b_0 .. block b_{nb-1};
    //   br_table(pc) ; end b_{nb-1}; code_{nb-1}; br dispatch; ... ; end b_0; code_0
    body.push(OP_BLOCK); body.push(BLOCK_EMPTY); // exit
    body.push(OP_LOOP); body.push(BLOCK_EMPTY); // dispatch
    for _ in 0..nb { body.push(OP_BLOCK); body.push(BLOCK_EMPTY); }
    lget(&mut body, layout.pc);
    body.push(OP_BR_TABLE);
    uleb(&mut body, nb as u64);
    for k in 0..nb { uleb(&mut body, (nb - 1 - k) as u64); } // depth for pc=k
    uleb(&mut body, nb as u64 + 1); // default -> exit

    for bi in (0..nb as usize).rev() {
        body.push(OP_END); // close b_bi (innermost first)
        emit_block(&mut body, &layout, f, &f.blocks[bi], bi as u32, &mut clo)?;
    }
    body.push(OP_END); // end dispatch loop
    body.push(OP_END); // end exit

    // out-of-range pc: return 0
    i64c(&mut body, 0);
    body.push(OP_RETURN);
    body.push(OP_END);
    Ok(finish(body))
}

fn finish(body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    uleb(&mut out, body.len() as u64);
    out.extend_from_slice(&body);
    out
}

fn lreg(_l: &Layout, r: Reg) -> u32 { r }

/// Emit code for one block. `bi` is this block's id; on a Jmp/Br it sets the target block's
/// parameter locals and writes the target id into `pc`, then branches back to the dispatch
/// loop. The innermost block depth for block `bi` is `bi` (b_0 is outermost, b_{nb-1}
/// innermost), so branching to the loop is depth `bi + 1`.
fn emit_block(out: &mut Vec<u8>, l: &Layout, f: &Func, b: &Block, bi: u32, clo: &mut alloc::collections::BTreeMap<u32, (u16, Vec<Reg>)>) -> Result<(), String> {
    // Copy this block's params into their registers (their local IS the param reg already,
    // because a jump sets param regs directly). Nothing to do.
    for ins in &b.insts {
        emit_inst(out, l, f, ins, clo)?;
    }
    // code for block `bi` lives inside blocks b_0..b_{i-1} then the dispatch loop, so the
    // loop label is at depth `bi` (b_0 is outermost).
    let loop_depth = bi;
    match &b.term {
        Term::Jmp(t, args) => {
            bind_params(out, f, *t, args);
            i32c(out, *t as i32);
            lset(out, l.pc);
            out.push(OP_BR);
            uleb(out, loop_depth as u64);
        }
        Term::Br(c, t, ta, e, ea) => {
            // if cond { bind t; pc=t } else { bind e; pc=e } ; br dispatch
            lget(out, lreg(l, *c));
            out.push(OP_I64_EQZ);
            out.push(OP_IF);
            out.push(BLOCK_EMPTY);
            bind_params(out, f, *e, ea);
            i32c(out, *e as i32);
            lset(out, l.pc);
            out.push(OP_ELSE);
            bind_params(out, f, *t, ta);
            i32c(out, *t as i32);
            lset(out, l.pc);
            out.push(OP_END);
            out.push(OP_BR);
            uleb(out, loop_depth as u64);
        }
        Term::Ret(r) => {
            lget(out, lreg(l, *r));
            out.push(OP_RETURN);
        }
        Term::Halt => {
            i64c(out, 0);
            out.push(OP_RETURN);
        }
    }
    Ok(())
}

/// Bind `target` block's parameter registers from `args` (phi resolution). Must read all
/// sources before writing (they may alias), so stage through the scratch `ret` local... but
/// args reference *source* registers; target params are distinct regs (SSA). Direct copy is
/// safe when no arg is itself a target param; to be robust we stage via `ret` one at a time.
fn bind_params(out: &mut Vec<u8>, f: &Func, target: u32, args: &[Reg]) {
    let tparams = &f.blocks[target as usize].params;
    for (p, a) in tparams.iter().zip(args) {
        // register ids are local ids directly.
        lget(out, *a);
        lset(out, *p);
    }
}

fn emit_inst(out: &mut Vec<u8>, l: &Layout, f: &Func, ins: &Inst, clo: &mut alloc::collections::BTreeMap<u32, (u16, Vec<Reg>)>) -> Result<(), String> {
    let dst = ins.dst();
    match ins {
        Inst::I64(r, v) => { i64c(out, *v); lset(out, lreg(l, *r)); }
        Inst::Null(r) => { i64c(out, 0); lset(out, lreg(l, *r)); }

        Inst::Bool(r, v) => { i64c(out, if *v { 1 } else { 0 }); lset(out, lreg(l, *r)); }
        Inst::Copy(r, a) => { lget(out, lreg(l, *a)); lset(out, lreg(l, *r)); }
        Inst::Neg(r, a) => { i64c(out, 0); lget(out, lreg(l, *a)); out.push(OP_I64_SUB); lset(out, lreg(l, *r)); }
        Inst::Not(r, a) => { lget(out, lreg(l, *a)); out.push(OP_I64_EQZ); out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, *r)); }
        Inst::Bin(r, op, a, b) => {
            if l.str_set.contains(a) && l.str_set.contains(b) && matches!(op, BinOp::Eq|BinOp::Ne|BinOp::Lt|BinOp::Gt|BinOp::Le|BinOp::Ge) {
                emit_str_cmp(out, l, *a, *b);
                // result = DICT_SCRATCH+32 (cmp: -1/0/1) -> bool by op
                i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // cmp
                match op {
                    BinOp::Eq => { i64c(out, 0); out.push(OP_I64_EQ); out.push(OP_I64_EXTEND_I32_U); }
                    BinOp::Ne => { i64c(out, 0); out.push(OP_I64_NE); out.push(OP_I64_EXTEND_I32_U); }
                    BinOp::Lt => { i64c(out, 0); out.push(OP_I64_LT_S); out.push(OP_I64_EXTEND_I32_U); }
                    BinOp::Gt => { i64c(out, 0); out.push(OP_I64_GT_S); out.push(OP_I64_EXTEND_I32_U); }
                    BinOp::Le => { i64c(out, 0); out.push(OP_I64_LE_S); out.push(OP_I64_EXTEND_I32_U); }
                    BinOp::Ge => { i64c(out, 0); out.push(OP_I64_GE_S); out.push(OP_I64_EXTEND_I32_U); }
                    _ => unreachable!(),
                }
                lset(out, lreg(l, *r));
            } else if matches!(op, BinOp::Add) && l.str_set.contains(a) && l.str_set.contains(b) {
                // concat into a fresh buffer at sp. Store intermediates in DICT_SCRATCH:
                // +0 ptr_a, +8 len_a, +16 ptr_b, +24 len_b, +32 total, +40 dst.
                // ptr_a = a>>>32
                i32c(out, DICT_SCRATCH as i32);
                lget(out, lreg(l, *a)); i64c(out, 32); out.push(OP_I64_SHR_U);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                // len_a = a & 0xffffffff
                i32c(out, (DICT_SCRATCH+8) as i32);
                lget(out, lreg(l, *a)); i64c(out, 0xffff_ffff); out.push(OP_I64_AND);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                // ptr_b = b>>>32
                i32c(out, (DICT_SCRATCH+16) as i32);
                lget(out, lreg(l, *b)); i64c(out, 32); out.push(OP_I64_SHR_U);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                // len_b = b & 0xffffffff
                i32c(out, (DICT_SCRATCH+24) as i32);
                lget(out, lreg(l, *b)); i64c(out, 0xffff_ffff); out.push(OP_I64_AND);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                // total = len_a + len_b
                i32c(out, (DICT_SCRATCH+32) as i32);
                i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                out.push(OP_I64_ADD);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                // dst = sp ; also save start at +48
                i32c(out, (DICT_SCRATCH+40) as i32);
                out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                i32c(out, (DICT_SCRATCH+48) as i32);
                out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U);
                out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                emit_str_copy(out, l, 0, 8);
                emit_str_copy(out, l, 16, 24);
                // result = (dst<<32) | total
                i32c(out, (DICT_SCRATCH+48) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 32); out.push(OP_I64_SHL);
                i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_OR);
                lset(out, lreg(l, *r));
                // sp += total
                out.push(OP_GLOBAL_GET); uleb(out,0);
                i32c(out, (DICT_SCRATCH+32) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
                out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out,0);
            } else if matches!(op, BinOp::Add) && l.list_set.contains(a) && l.list_set.contains(b) {
                emit_concat_wasm(out, l, *r, *a, *b);
            } else {
                emit_bin(out, l, *r, *op, *a, *b)?;
            }
        }
        Inst::Str(r, text) => {
            if let Some((off, len)) = l.strings.get(text) {
                let packed = ((*off as i64) << 32) | (*len as i64);
                i64c(out, packed); lset(out, lreg(l, *r));
            } else { i64c(out, 0); lset(out, lreg(l, *r)); }
        }
        Inst::Call(r, fi, args) => {
            for a in args { lget(out, lreg(l, *a)); }
            out.push(OP_CALL);
            uleb(out, (l.func_base as u64) + (*fi as u64));
            lset(out, lreg(l, *r));
        }
        Inst::MakeClosure(r, fidx, caps) => {
            clo.insert(*r, (*fidx, caps.clone()));
            i64c(out, 0); lset(out, lreg(l, *r)); // value unused; closure identity is compile-time
        }
        Inst::CallInd(r, fp, arg) => {
            let (tgt, caps) = clo.get(fp).cloned().ok_or_else(|| String::from("wasm: CallInd on non-static closure; use the interpreter"))?;
            for c in &caps { lget(out, lreg(l, *c)); }
            lget(out, lreg(l, *arg));
            out.push(OP_CALL); uleb(out, (l.func_base + tgt as u32) as u64);
            lset(out, lreg(l, *r));
        }
        Inst::CallInd2(r, fp, a1, a2) => {
            let (tgt, caps) = clo.get(fp).cloned().ok_or_else(|| String::from("wasm: CallInd2 on non-static closure; use the interpreter"))?;
            for c in &caps { lget(out, lreg(l, *c)); }
            lget(out, lreg(l, *a1));
            lget(out, lreg(l, *a2));
            out.push(OP_CALL); uleb(out, (l.func_base + tgt as u32) as u64);
            lset(out, lreg(l, *r));
        }
        Inst::Apply(r, fp, args) => {
            let (tgt, caps) = clo.get(fp).cloned().ok_or_else(|| String::from("wasm: Apply on non-static closure; use the interpreter"))?;
            for c in &caps { lget(out, lreg(l, *c)); }
            for a in args { lget(out, lreg(l, *a)); }
            out.push(OP_CALL); uleb(out, (l.func_base + tgt as u32) as u64);
            lset(out, lreg(l, *r));
        }
        Inst::RecvTag(r, _) | Inst::RecvAny(r) | Inst::MapOp(r, _, _)
        | Inst::Syscall(r, _) | Inst::MemLoad(r, _) | Inst::MemAlloc(r, _) | Inst::AtomicOp(r, _, _) | Inst::FnAddr(r, _) | Inst::VecOp(r, _, _) | Inst::StrLenBytes(r, _) | Inst::StrCharCount(r, _) | Inst::LocalAlloc(r, _) | Inst::LocalGet(r, _, _) => { i64c(out, 0); lset(out, lreg(l, *r)); }
        Inst::LocalSet(_, _, _) => {}
        Inst::CtxSwitch(_, _) => {}
        Inst::MemStore(_, _) => {}
        Inst::CollOp(r, op, args) => {
            use crate::ssa::CollOp;
            match op {
                CollOp::NewDict => {
                    const CAP: i32 = 4096;
                    let size = ((CAP*2 + 2) * 8) as i32;
                    let npairs = (args.len()/2) as i64;
                    out.push(OP_GLOBAL_GET); uleb(out, 0); out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, *r));
                    // count
                    lget(out, lreg(l, *r)); out.push(OP_I32_WRAP_I64); i64c(out, npairs); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    // cap
                    lget(out, lreg(l, *r)); out.push(OP_I32_WRAP_I64); i64c(out, CAP as i64); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 8);
                    // pairs from 16
                    for (i,a) in args.iter().enumerate() {
                        lget(out, lreg(l, *r)); out.push(OP_I32_WRAP_I64);
                        lget(out, lreg(l, *a)); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, (16 + i*8) as u64);
                    }
                    out.push(OP_GLOBAL_GET); uleb(out, 0); out.push(OP_I32_CONST); sleb(out, size as i64); out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out, 0);
                }
                CollOp::DictSet if l.dict_set.contains(&args[0]) => {
                    let dict = args[0]; let key = args[1]; let val = args[2];
                    // hit flag = 0
                    i32c(out, (DICT_SCRATCH + 8) as i32); i64c(out, 0); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    i32c(out, 0); lset(out, l.pc);
                    out.push(OP_BLOCK); out.push(BLOCK_EMPTY);
                    out.push(OP_LOOP); out.push(BLOCK_EMPTY);
                    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out, 1);
                    // if k==key { v=val; flag=1 }
                    push_entry_addr(out, l, dict, 0); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                    lget(out, lreg(l, key)); out.push(OP_I64_EQ);
                    out.push(OP_IF); out.push(BLOCK_EMPTY);
                    push_entry_addr(out, l, dict, 8); lget(out, lreg(l, val)); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    i32c(out, (DICT_SCRATCH + 8) as i32); i64c(out, 1); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    out.push(OP_END);
                    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out, 1); out.push(OP_I32_ADD); lset(out, l.pc);
                    out.push(OP_BR); uleb(out, 0);
                    out.push(OP_END); out.push(OP_END);
                    // if flag==0 append at dict+16+count*16
                    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0); out.push(OP_I64_EQZ);
                    out.push(OP_IF); out.push(BLOCK_EMPTY);
                    // addr_k = dict+16+count*16
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64);
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0); // count
                    i64c(out, 16); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
                    lget(out, lreg(l, key)); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    // addr_v = same + 8
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64);
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                    i64c(out, 16); out.push(OP_I64_MUL); i64c(out, 24); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
                    lget(out, lreg(l, val)); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    // count++
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64);
                    lget(out, lreg(l, dict)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                    i64c(out, 1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    out.push(OP_END);
                    lget(out, lreg(l, dict)); lset(out, lreg(l, *r));
                }
                CollOp::DictSet => {
                    // list index-set: list[idx]=v
                    lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64);
                    lget(out, lreg(l, args[1])); i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
                    lget(out, lreg(l, args[2])); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    lget(out, lreg(l, args[0])); lset(out, lreg(l, *r));
                }
                CollOp::DictGetOr => {
                    emit_dict_lookup_wasm(out, l, args[0], args[1], args[2], *r);
                }
                CollOp::NewList => {
                    // list = [len@0][cap@8][elements from 16]; bump-allocate (CAP+2) words.
                    const CAP: i32 = 4096;
                    let size = ((CAP + 2) * 8) as i32;
                    // base = sp; sp += size
                    out.push(OP_GLOBAL_GET); uleb(out, 0);          // [sp] (i32)
                    out.push(OP_I64_EXTEND_I32_U);                 // widen to i64
                    lset(out, lreg(l, *r));                         // save base in r (i64)
                    // store len = nargs at base+0
                    lget(out, lreg(l, *r));
                    out.push(OP_I32_WRAP_I64);
                    i64c(out, args.len() as i64); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                    // store cap at base+8
                    lget(out, lreg(l, *r));
                    out.push(OP_I32_WRAP_I64);
                    i64c(out, CAP as i64); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 8);
                    // elements from 16
                    for (i, a) in args.iter().enumerate() {
                        lget(out, lreg(l, *r)); out.push(OP_I32_WRAP_I64);
                        lget(out, lreg(l, *a)); out.push(OP_I64_STORE); uleb(out, 3); uleb(out, (16 + i*8) as u64);
                    }
                    // sp += size
                    out.push(OP_GLOBAL_GET); uleb(out, 0);
                    out.push(OP_I32_CONST); sleb(out, size as i64);
                    out.push(OP_I32_ADD);
                    out.push(OP_GLOBAL_SET); uleb(out, 0);
                }
                CollOp::Len => {
                    if l.str_set.contains(&args[0]) {
                        // string length = low 32 bits of packed value
                        lget(out, lreg(l, args[0])); i64c(out, 0xffff_ffff); out.push(OP_I64_AND);
                        lset(out, lreg(l, *r));
                    } else {
                        lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64);
                        out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                        lset(out, lreg(l, *r));
                    }
                }
                CollOp::DictGet if l.dict_set.contains(&args[0]) => {
                    // dict lookup with default 0
                    // need a reg holding 0: use r as scratch? emit lookup writes dst=r; default via a 0 const local is
                    // required — synthesize by storing 0 to DICT_SCRATCH then scanning. Simplest: use dflt=r after
                    // setting r=0.
                    i64c(out, 0); lset(out, lreg(l, *r));
                    emit_dict_lookup_wasm(out, l, args[0], args[1], *r, *r);
                }
                CollOp::ListGet | CollOp::DictGet if l.str_set.contains(&args[0]) => {
                    // s[i] -> byte at ptr+i (i64)
                    lget(out, lreg(l, args[0])); i64c(out, 32); out.push(OP_I64_SHR_U); out.push(OP_I32_WRAP_I64); // ptr
                    lget(out, lreg(l, args[1])); out.push(OP_I32_WRAP_I64); // i
                    out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
                    out.push(OP_I64_EXTEND_I32_U);
                    lset(out, lreg(l, *r));
                }
                CollOp::ListGet | CollOp::DictGet => {
                    lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64); // base
                    lget(out, lreg(l, args[1]));                            // idx (i64)
                    i64c(out, 8); out.push(OP_I64_MUL);                     // idx*8
                    i64c(out, 16); out.push(OP_I64_ADD);                    // +16
                    out.push(OP_I32_WRAP_I64);                              // offset i32
                    out.push(OP_I32_ADD);                                   // addr
                    out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                    lset(out, lreg(l, *r));
                }
                CollOp::Slice if l.str_set.contains(&args[0]) => {
                    // substring: ptr=vals[0]>>32; start=args[1]; end=args[2]; newlen=end-start.
                    // scratch: +0 ptr, +8 start, +16 end, +24 newptr(dst), +32 i
                    unpack_str(out, l, args[0], 0);
                    i32c(out, (DICT_SCRATCH+8) as i32); lget(out, lreg(l, args[1])); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                    i32c(out, (DICT_SCRATCH+16) as i32); lget(out, lreg(l, args[2])); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                    // dst = sp
                    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_GLOBAL_GET); uleb(out,0); out.push(OP_I64_EXTEND_I32_U); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
                    // i = start
                    lget(out, lreg(l, args[1])); out.push(OP_I32_WRAP_I64); lset(out, l.pc);
                    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); out.push(OP_LOOP); out.push(BLOCK_EMPTY);
                    // if i >= end break
                    lget(out, l.pc); out.push(OP_I64_EXTEND_I32_U);
                    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                    out.push(OP_I64_GE_S); out.push(OP_BR_IF); uleb(out,1);
                    // dst byte addr = dst + (i - start)
                    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
                    lget(out, l.pc);
                    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
                    out.push(OP_I32_SUB); out.push(OP_I32_ADD);
                    // value = load8u(ptr + i)
                    i32c(out, (DICT_SCRATCH+0) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
                    lget(out, l.pc); out.push(OP_I32_ADD); out.push(OP_I32_LOAD8_U); uleb(out,0); uleb(out,0);
                    out.push(OP_I32_STORE8); uleb(out,0); uleb(out,0);
                    lget(out, l.pc); out.push(OP_I32_CONST); sleb(out,1); out.push(OP_I32_ADD); lset(out, l.pc);
                    out.push(OP_BR); uleb(out,0);
                    out.push(OP_END); out.push(OP_END);
                    // result = (dst<<32) | (end-start)
                    i32c(out, (DICT_SCRATCH+24) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 32); out.push(OP_I64_SHL);
                    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                    out.push(OP_I64_SUB); out.push(OP_I64_OR);
                    lset(out, lreg(l, *r));
                    // sp += newlen
                    out.push(OP_GLOBAL_GET); uleb(out,0);
                    i32c(out, (DICT_SCRATCH+16) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                    i32c(out, (DICT_SCRATCH+8) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
                    out.push(OP_I64_SUB); out.push(OP_I32_WRAP_I64);
                    out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out,0);
                }
                _ => { i64c(out, 0); lset(out, lreg(l, *r)); }
            }
        }
        Inst::GenNew(r, fidx, args) => {
            // Per-instance block from the bump heap. Layout: [count@0][cursor@8][values from 16].
            // The block pointer is the handle (in r) and is pushed on the active-pointer stack so
            // that Yield (possibly in a nested generator) writes to THIS block, not a shared one.
            let bytes = (GEN_BLOCK_WORDS * 8) + 16;
            out.push(OP_GLOBAL_GET); uleb(out, 0);                    // sp:i32
            out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, *r));    // handle = sp
            // block[0]=0, block[8]=0
            lget(out, lreg(l, *r)); out.push(OP_I32_WRAP_I64); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
            lget(out, lreg(l, *r)); out.push(OP_I32_WRAP_I64); i32c(out, 8); out.push(OP_I32_ADD); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
            // sp += bytes
            out.push(OP_GLOBAL_GET); uleb(out, 0); i32c(out, bytes as i32); out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out, 0);
            // push handle on active stack
            gen_push_active(out, *r);
            // run the generator body (its Yield writes to this block)
            for a in args { lget(out, lreg(l, *a)); }
            out.push(OP_CALL); uleb(out, (l.func_base + *fidx as u32) as u64);
            gen_pop_active(out);
        }
        Inst::GenStep(v, found, gen) => {
            // count = g[0]; cursor = g[8]; has = cursor<count; vin = g[16+cursor*8]; cursor += has.
            // has is staged in a scratch cell (GEN_ACTIVE+0x2010) so we can reuse it twice.
            i32c(out, (GEN_ACTIVE + 0x2010) as i32);
            lget(out, lreg(l, *gen)); out.push(OP_I32_WRAP_I64); i32c(out, 8); out.push(OP_I32_ADD); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // cursor
            lget(out, lreg(l, *gen)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // count
            out.push(OP_I64_LT_S); out.push(OP_I64_EXTEND_I32_U);
            out.push(OP_I64_STORE); uleb(out,3); uleb(out,0); // has cell
            // vin = g[16 + cursor*8]
            lget(out, lreg(l, *gen)); out.push(OP_I32_WRAP_I64);
            lget(out, lreg(l, *gen)); out.push(OP_I32_WRAP_I64); i32c(out, 8); out.push(OP_I32_ADD); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // cursor
            i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64);
            out.push(OP_I32_ADD); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
            lset(out, lreg(l, *v));
            // found := has
            i32c(out, (GEN_ACTIVE + 0x2010) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
            lset(out, lreg(l, *found));
            // cursor += has ; store g[8]
            lget(out, lreg(l, *gen)); out.push(OP_I32_WRAP_I64); i32c(out, 8); out.push(OP_I32_ADD);
            lget(out, lreg(l, *gen)); out.push(OP_I32_WRAP_I64); i32c(out, 8); out.push(OP_I32_ADD); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // cursor
            i32c(out, (GEN_ACTIVE + 0x2010) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // has
            out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
        }
        Inst::SpawnTask(r, fidx, args) => {
            out.push(OP_GLOBAL_GET); uleb(out, 0);
            out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, *r));
            out.push(OP_GLOBAL_GET); uleb(out, 0);
            for a in args { lget(out, lreg(l, *a)); }
            out.push(OP_CALL); uleb(out, (l.func_base + *fidx as u32) as u64);
            out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
            out.push(OP_GLOBAL_GET); uleb(out, 0); out.push(OP_I32_CONST); sleb(out, 8); out.push(OP_I32_ADD); out.push(OP_GLOBAL_SET); uleb(out, 0);
        }
        Inst::Await(r, h) => {
            lget(out, lreg(l, *h)); out.push(OP_I32_WRAP_I64);
            out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
            lset(out, lreg(l, *r));
        }
        Inst::SpawnDyn(r, _, _) => { i64c(out, 0); lset(out, lreg(l, *r)); }
        Inst::Yield(val) => {
            // blockptr = active[count-1]; cache at scratch cell (GEN_ACTIVE+0x1000) as an i32 address.
            i32c(out, (GEN_ACTIVE + 0x1000) as i32);   // [addr:i32]
            gen_top_active(out);                        // [addr, blockptr:i64]
            out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
            // addr = blockptr + 16 + count*8  where count = blockptr[0]
            i32c(out, (GEN_ACTIVE + 0x1000) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // blockptr i64
            i32c(out, (GEN_ACTIVE + 0x1000) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // blockptr i64 (2nd)
            out.push(OP_I32_WRAP_I64);                                  // blockptr i32 (address for load)
            out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);            // count i64
            i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD); // off
            out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64);            // addr:i32
            lget(out, lreg(l, *val)); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
            // blockptr[0] += 1 : addr={blockptr:i32}, val = blockptr[0]+1
            i32c(out, (GEN_ACTIVE + 0x1000) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // blockptr i64
            out.push(OP_I32_WRAP_I64);                                  // [addr:i32]
            i32c(out, (GEN_ACTIVE + 0x1000) as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // blockptr i64
            out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // count i64
            i64c(out, 1); out.push(OP_I64_ADD);
            out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
        }
        Inst::TyOf(r, _) => { i64c(out, 0); lset(out, lreg(l, *r)); }
        Inst::SendMsgTo(_, _) => { }
        Inst::RecvMsg(r) => { i64c(out, 0); lset(out, lreg(l, *r)); }
        Inst::CallExtern(_, _, _) => { return Err("ssa: unresolved extern call (link before codegen)".into()); }
        Inst::Print(a) => {
            if l.str_set.contains(a) {
                // ptr = val >>> 32 ; len = val & 0xffffffff
                lget(out, lreg(l, *a)); i64c(out, 32); out.push(OP_I64_SHR_U);
                lget(out, lreg(l, *a)); i64c(out, 0xffff_ffff); out.push(OP_I64_AND);
                out.push(OP_CALL); uleb(out, 1); // printstr
            } else {
                lget(out, lreg(l, *a));
                out.push(OP_CALL); uleb(out, 0); // print
            }
        }
        Inst::RefNew(r, init) => {
            // bump-allocate 8 bytes: sp = global0 (i32); store init at sp; result addr = sp; sp += 8.
            // addr (i32) -> widen to i64 for the SSA register; i64.store needs i32 offset base.
            out.push(OP_GLOBAL_GET); uleb(out, 0);            // [sp]
            lget(out, lreg(l, *init));                          // [sp, init]
            out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0); // i64.store align=3 offset=0  -> []
            out.push(OP_GLOBAL_GET); uleb(out, 0);              // [sp]
            out.push(OP_I64_EXTEND_I32_U);                      // [addr as i64]
            lset(out, lreg(l, *r));
            out.push(OP_GLOBAL_GET); uleb(out, 0);              // sp
            out.push(OP_I32_CONST); sleb(out, 8);
            out.push(OP_I32_ADD);
            out.push(OP_GLOBAL_SET); uleb(out, 0);
        }
        Inst::RefGet(r, cell) => {
            lget(out, lreg(l, *cell));
            out.push(OP_I32_WRAP_I64);                          // addr i32
            out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
            lset(out, lreg(l, *r));
        }
        Inst::RefSet(cell, val) => {
            lget(out, lreg(l, *cell));
            out.push(OP_I32_WRAP_I64);
            lget(out, lreg(l, *val));
            out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
        }
        Inst::ObjSet(_, _, _) | Inst::ObjRelease(_)
        | Inst::ObjRoot(_) | Inst::Schedule(_) | Inst::SendMsg(_, _) => { /* gated out of wasm subset */ }
        Inst::Builtin(r, b, args) => {
            if matches!(b, crate::ir::B::Append) && args.len() == 2 {
                // store val at [base + 16 + len*8]:
                lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64);   // base
                lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64);   // base
                out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);        // len (i64)
                i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD);
                out.push(OP_I32_WRAP_I64);                                // offset i32
                out.push(OP_I32_ADD);                                     // addr
                lget(out, lreg(l, args[1]));                              // val
                out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                // len = [base] + 1
                lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64);
                lget(out, lreg(l, args[0])); out.push(OP_I32_WRAP_I64);
                out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
                i64c(out, 1); out.push(OP_I64_ADD);
                out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
                lget(out, lreg(l, args[0])); lset(out, lreg(l, *r));
            } else if matches!(b, crate::ir::B::Upper | crate::ir::B::Lower) && l.str_set.contains(&args[0]) {
                emit_str_case(out, l, args[0], *r, matches!(b, crate::ir::B::Upper));
            } else if matches!(b, crate::ir::B::Strip) && l.str_set.contains(&args[0]) {
                emit_str_trim(out, l, args[0], *r);
            } else if matches!(b, crate::ir::B::Find) && l.str_set.contains(&args[0]) && l.str_set.contains(&args[1]) {
                emit_str_find(out, l, args[0], args[1], *r);
            } else if matches!(b, crate::ir::B::Replace) && args.len()==3 && l.str_set.contains(&args[0]) && l.str_set.contains(&args[1]) && l.str_set.contains(&args[2]) {
                emit_str_replace(out, l, args[0], args[1], args[2], *r);
            } else if matches!(b, crate::ir::B::Split) && args.len()==2 && l.str_set.contains(&args[0]) && l.str_set.contains(&args[1]) {
                emit_str_split(out, l, args[0], args[1], *r);
            } else if matches!(b, crate::ir::B::IndexOf | crate::ir::B::Contains) && args.len() == 2 {
                // linear scan: for i in 0..len: if list[i] == val -> found.  IndexOf returns i or -1;
                // Contains returns 1/0.  `args[0]` is the list, `args[1]` the value.
                emit_list_search(out, l, args[0], args[1], *r, matches!(b, crate::ir::B::Contains));
            } else { i64c(out, 0); lset(out, lreg(l, *r)); }
        }
        Inst::NewRec(r, fields) => {
            // bump-allocate nfields*8 bytes; base = sp; store each provided field at idx*8; sp += size.
            let size: i64 = (l.nfields.max(1) as i64) * 8;
            // base -> local scratch? We need base for stores and result. Keep sp on stack via global.
            for (name, reg) in fields {
                if let Some(idx) = l.field_index.get(name) {
                    out.push(OP_GLOBAL_GET); uleb(out, 0);              // [sp]
                    out.push(OP_I32_CONST); sleb(out, (*idx as i64) * 8);
                    out.push(OP_I32_ADD);                               // [addr]
                    lget(out, lreg(l, *reg));                           // [addr, val]
                    out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0); // []
                }
            }
            out.push(OP_GLOBAL_GET); uleb(out, 0);
            out.push(OP_I64_EXTEND_I32_U);
            lset(out, lreg(l, *r));
            out.push(OP_GLOBAL_GET); uleb(out, 0);
            out.push(OP_I32_CONST); sleb(out, size);
            out.push(OP_I32_ADD);
            out.push(OP_GLOBAL_SET); uleb(out, 0);
        }
        Inst::FieldGet(r, rec, name) => {
            lget(out, lreg(l, *rec));
            out.push(OP_I32_WRAP_I64);
            let idx = *l.field_index.get(name).unwrap_or(&0) as i64;
            if idx != 0 { out.push(OP_I32_CONST); sleb(out, idx * 8); out.push(OP_I32_ADD); }
            out.push(OP_I64_LOAD); uleb(out, 3); uleb(out, 0);
            lset(out, lreg(l, *r));
        }
        Inst::FieldSet(r, rec, name, val) => {
            lget(out, lreg(l, *rec));
            out.push(OP_I32_WRAP_I64);
            let idx = *l.field_index.get(name).unwrap_or(&0) as i64;
            if idx != 0 { out.push(OP_I32_CONST); sleb(out, idx * 8); out.push(OP_I32_ADD); }
            lget(out, lreg(l, *val));
            out.push(OP_I64_STORE); uleb(out, 3); uleb(out, 0);
            lget(out, lreg(l, *rec));
            lset(out, lreg(l, *r));
        }
        Inst::NewAgg(r, _) | Inst::AggGet(r, _, _) | Inst::AggSet(r, _, _, _)
        | Inst::MakeThunk(r, _, _) | Inst::Force(r, _)
        | Inst::ArrOp(r, _, _)
        | Inst::NewObj(r, _) | Inst::ObjGet(r, _, _) => {
            i64c(out, 0); lset(out, lreg(l, *r)); // aggregates/closures are interpreter-only
        }
    }
    let _ = (dst, f);
    Ok(())
}

/// `r = list.indexOf(val)` (or `list.contains(val)` when `as_bool`): linear scan comparing i64
/// elements; IndexOf yields the index or -1, Contains yields 1/0. Uses a small loop with locals.
fn emit_list_search(out: &mut Vec<u8>, l: &Layout, list: Reg, val: Reg, r: Reg, as_bool: bool) {
    // result local holds -1 initially (or 0 for contains). Reuse the ret scratch? We need two i64
    // temporaries: index i and len. Use the layout's ret local for i and pc? Cleaner: allocate two
    // extra locals is not possible here (locals declared up front). Use stack via memory scratch at
    // LIST_SEARCH_SCRATCH (48 bytes): +0 len, +8 i, +16 result, +24 val, +32 list.
    const S: i32 = 0x2F000; // scratch just below STR_DATA (0x30000)
    // store list, val, len, i=0, result=-1
    i32c(out, S+32); lget(out, lreg(l, list)); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, S+24); lget(out, lreg(l, val)); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, S+0); lget(out, lreg(l, list)); out.push(OP_I32_WRAP_I64); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, S+8); i64c(out, 0); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    i32c(out, S+16); i64c(out, -1); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    // loop: block/loop. condition i < len && result == -1
    out.push(OP_BLOCK); out.push(BLOCK_EMPTY); // exit
    out.push(OP_LOOP); out.push(BLOCK_EMPTY);  // continue
    // if !(i < len) -> br exit (depth 1)
    i32c(out, S+8); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    i32c(out, S+0); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_LT_S);
    out.push(OP_I32_EQZ); out.push(OP_BR_IF); uleb(out, 1);
    // if result != -1 (already found) -> br exit
    i32c(out, S+16); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, -1); out.push(OP_I64_NE);
    out.push(OP_BR_IF); uleb(out, 1);
    // elem = list[i] : addr = list + 16 + i*8
    i32c(out, S+32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); out.push(OP_I32_WRAP_I64);
    i32c(out, S+8); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 8); out.push(OP_I64_MUL); i64c(out, 16); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64); out.push(OP_I32_ADD);
    out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    // compare to val
    i32c(out, S+24); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0);
    out.push(OP_I64_EQ);
    // if equal -> result = i ; (for contains set 1)
    out.push(OP_IF); out.push(BLOCK_EMPTY);
    i32c(out, S+16);
    if as_bool { i64c(out, 1); } else { i32c(out, S+8); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); }
    out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_END);
    // i += 1
    i32c(out, S+8); i32c(out, S+8); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 1); out.push(OP_I64_ADD); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
    out.push(OP_BR); uleb(out, 0); // continue loop
    out.push(OP_END); // end loop
    out.push(OP_END); // end block
    // result: if contains -> 1 if result==1 else 0 (already stored as 1/0-ish). For IndexOf result stays -1 or i.
    if as_bool {
        i32c(out, S+16); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out, 0); out.push(OP_I64_GT_S);
        out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, r));
    } else {
        i32c(out, S+16); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); lset(out, lreg(l, r));
    }
}

/// Push generator block handle (in reg `r`) onto the active-pointer stack at GEN_ACTIVE.
fn gen_push_active(out: &mut Vec<u8>, r: Reg) {
    // addr = GEN_ACTIVE+8 + count*8  (i32)
    i32c(out, GEN_ACTIVE as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // count (i64)
    i64c(out, 8); out.push(OP_I64_MUL); i64c(out, (GEN_ACTIVE + 8) as i64); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64); // [addr:i32]
    lget(out, r); out.push(OP_I64_STORE); uleb(out,3); uleb(out,0); // store handle at addr
    // count += 1
    i32c(out, GEN_ACTIVE as i32);                              // [addr:i32]
    i32c(out, GEN_ACTIVE as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_ADD); // [addr, count+1:i64]
    out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
}

fn gen_pop_active(out: &mut Vec<u8>) {
    i32c(out, GEN_ACTIVE as i32);
    i32c(out, GEN_ACTIVE as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); i64c(out,1); out.push(OP_I64_SUB);
    out.push(OP_I64_STORE); uleb(out,3); uleb(out,0);
}

/// Push the top-of-active-stack block pointer (i64) onto the wasm value stack.
fn gen_top_active(out: &mut Vec<u8>) {
    i32c(out, GEN_ACTIVE as i32); out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // count
    i64c(out, 1); out.push(OP_I64_SUB); // count-1
    i64c(out, 8); out.push(OP_I64_MUL); i64c(out, (GEN_ACTIVE + 8) as i64); out.push(OP_I64_ADD); out.push(OP_I32_WRAP_I64);
    out.push(OP_I64_LOAD); uleb(out,3); uleb(out,0); // blockptr (i64)
}

fn emit_bin(out: &mut Vec<u8>, l: &Layout, r: Reg, op: BinOp, a: Reg, b: Reg) -> Result<(), String> {
    match op {
        BinOp::DivU | BinOp::ModU => {
            lget(out, lreg(l, a)); lget(out, lreg(l, b));
            out.push(if matches!(op, BinOp::DivU) { 0x80 } else { 0x82 }); // i64.div_u / i64.rem_u
            lset(out, lreg(l, r));
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
            lget(out, lreg(l, a));
            lget(out, lreg(l, b));
            out.push(match op {
                BinOp::Add => OP_I64_ADD,
                BinOp::Sub => OP_I64_SUB,
                BinOp::Mul => OP_I64_MUL,
                BinOp::Div => OP_I64_DIV_S,
                _ => OP_I64_REM_S,
            });
            lset(out, lreg(l, r));
        }
        BinOp::LtU | BinOp::GtU | BinOp::LeU | BinOp::GeU => {
            lget(out, lreg(l, a)); lget(out, lreg(l, b));
            out.push(match op { BinOp::LtU=>(0x54), BinOp::GtU=>(0x56), BinOp::LeU=>(0x58), _=>(0x5a) });
            out.push(OP_I64_EXTEND_I32_U); lset(out, lreg(l, r));
        }
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
            lget(out, lreg(l, a));
            lget(out, lreg(l, b));
            out.push(match op {
                BinOp::Eq => OP_I64_EQ,
                BinOp::Ne => OP_I64_NE,
                BinOp::Lt => OP_I64_LT_S,
                BinOp::Gt => OP_I64_GT_S,
                BinOp::Le => OP_I64_LE_S,
                _ => OP_I64_GE_S,
            });
            out.push(OP_I64_EXTEND_I32_U);
            lset(out, lreg(l, r));
        }
        BinOp::And | BinOp::Or => {
            lget(out, lreg(l, a)); i64c(out, 0); out.push(OP_I64_NE);
            lget(out, lreg(l, b)); i64c(out, 0); out.push(OP_I64_NE);
            out.push(if matches!(op, BinOp::And) { OP_I32_AND } else { OP_I32_OR });
            out.push(OP_I64_EXTEND_I32_U);
            lset(out, lreg(l, r));
        }
    }
    Ok(())
}

impl SsaWasmBackend {
    /// Compile an SSA program to a `.wasm` module.
    pub fn compile_ssa(&self, program: &Program) -> Result<Vec<u8>, String> {
        if !ssa_wasm_supported(program) {
            return Err("ssa-wasm32: program uses constructs outside the wasm subset".into());
        }
        build_module(program)
    }
}


/// Whether every function is in the wasm subset (ints/bools/locals/calls/print, no strings).
pub fn ssa_wasm_supported(p: &Program) -> bool {
    !p.funcs.is_empty() && p.funcs.iter().all(|f| {
        f.blocks.iter().all(|b| b.insts.iter().all(|i| !matches!(i,
            Inst::NewAgg(..) | Inst::AggGet(..) | Inst::AggSet(..)
            | Inst::MakeThunk(..) | Inst::Force(..)
            | Inst::ArrOp(..)
            | Inst::NewObj(..) | Inst::ObjGet(..) | Inst::ObjSet(..) | Inst::ObjRelease(..) | Inst::ObjRoot(..) | Inst::Schedule(..) | Inst::SendMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..) | Inst::MapOp(..)
            | Inst::Syscall(..) | Inst::MemLoad(..) | Inst::MemStore(..) | Inst::MemAlloc(..) | Inst::AtomicOp(..) | Inst::FnAddr(..) | Inst::CtxSwitch(..) | Inst::VecOp(..) | Inst::StrLenBytes(..) | Inst::StrCharCount(..) | Inst::LocalAlloc(..) | Inst::LocalGet(..) | Inst::LocalSet(..))))
    })
}

fn build_module(program: &Program) -> Result<Vec<u8>, String> {
    // Reachability from main (func 0). Unreachable functions may use higher-order constructs
    // (Apply on a closure *parameter*, etc.) that the wasm backend emits via static dispatch only;
    // replace them with a trivial stub so they don't block compilation and can never be called.
    let mut reach: alloc::collections::BTreeSet<usize> = alloc::collections::BTreeSet::new();
    if !program.funcs.is_empty() {
        let mut st = alloc::vec![0usize];
        while let Some(fi) = st.pop() {
            if !reach.insert(fi) { continue; }
            if let Some(f) = program.funcs.get(fi) {
                for b in &f.blocks { for ins in &b.insts { match ins {
                    Inst::Call(_, t, _) => st.push(*t as usize),
                    Inst::MakeClosure(_, t, _) => st.push(*t as usize),
                    Inst::FnAddr(_, t) => st.push(*t as usize),
                    Inst::GenNew(_, t, _) => st.push(*t as usize),
                    Inst::SpawnTask(_, t, _) => st.push(*t as usize),
                    _ => {}
                } } }
            }
        }
    }
    let stub = crate::ssa_native::stub_func();
    let owned: alloc::vec::Vec<Func> = program.funcs.iter().enumerate()
        .map(|(i, f)| if reach.contains(&i) { f.clone() } else { stub.clone() })
        .collect();
    let funcs = &owned;
    // Global record field layout (union of every field used by NewRec/FieldGet/FieldSet, sorted).
    let mut names: alloc::collections::BTreeSet<&str> = alloc::collections::BTreeSet::new();
    for f in funcs {
        for b in &f.blocks { for ins in &b.insts {
            match ins {
                Inst::NewRec(_, fields) => { for (n, _) in fields { names.insert(n.as_str()); } }
                Inst::FieldGet(_, _, n) | Inst::FieldSet(_, _, n, _) => { names.insert(n.as_str()); }
                _ => {}
            }
        } }
    }
    let field_index: alloc::collections::BTreeMap<String, u32> = names.into_iter().enumerate().map(|(i, n)| (String::from(n), i as u32)).collect();
    let nfields = field_index.len() as u32;
    // String literals -> data segment, placed at STR_DATA (0x30000, above DICT_SCRATCH).
    const STR_DATA: u32 = 0x30000;
    let mut strings: alloc::collections::BTreeMap<String, (u32, u32)> = alloc::collections::BTreeMap::new();
    let mut str_blob: Vec<u8> = Vec::new();
    {
        for f in funcs { for b in &f.blocks { for ins in &b.insts {
            if let Inst::Str(_, text) = ins {
                if !strings.contains_key(text) {
                    let off = STR_DATA + str_blob.len() as u32;
                    str_blob.extend_from_slice(text.as_bytes());
                    strings.insert(text.clone(), (off, text.len() as u32));
                }
            }
        } } }
    }

    // types: type0 = (i64)->() (print), type(1+np) = (i64^np)->i64. Allow up to 8 params so
    // closures pass their captured values as leading arguments.
    const MAXP: u64 = 8;
    let mut types = Vec::new();
    uleb(&mut types, (if strings.is_empty() { 1 } else { 2 }) + (MAXP + 1));
    types.push(0x60); uleb(&mut types, 1); types.push(T_I64); uleb(&mut types, 0);
    for np in 0..=MAXP {
        types.push(0x60); uleb(&mut types, np);
        for _ in 0..np { types.push(T_I64); }
        uleb(&mut types, 1); types.push(T_I64);
    }

    // printstr signature + import only when the program uses strings.
    let has_str = !strings.is_empty();
    let printstr_type = 1 + (MAXP + 1) as u64;
    if has_str { types.push(0x60); uleb(&mut types, 2); types.push(T_I64); types.push(T_I64); uleb(&mut types, 0); }

    let mut imports = Vec::new();
    uleb(&mut imports, if has_str { 2 } else { 1 });
    uleb(&mut imports, 3); imports.extend_from_slice(b"env");
    uleb(&mut imports, 5); imports.extend_from_slice(b"print");
    imports.push(0x00); uleb(&mut imports, 0);
    if has_str {
        uleb(&mut imports, 3); imports.extend_from_slice(b"env");
        uleb(&mut imports, 8); imports.extend_from_slice(b"printstr");
        imports.push(0x00); uleb(&mut imports, printstr_type);
    }
    let func_base: u32 = if has_str { 2 } else { 1 };

    let mut funct = Vec::new();
    uleb(&mut funct, funcs.len() as u64);
    for f in funcs {
        let np = f.blocks.get(0).map(|b| b.params.len()).unwrap_or(0) as u64;
        if np > MAXP { return Err("ssa-wasm32: function has too many params".into()); }
        uleb(&mut funct, 1 + np);
    }

    let mut mem = Vec::new();
    // memory: min 16 pages (1 MiB) so the bump allocator has headroom for records/refs.
    uleb(&mut mem, 1); mem.push(0x00); uleb(&mut mem, 16);

    // global: sp i32 mutable = 0 (unused by SSA backend but keeps ABI simple)
    let mut glob = Vec::new();
    uleb(&mut glob, 1); glob.push(T_I32); glob.push(0x01);
    i32c(&mut glob, 16); glob.push(OP_END);

    let mut exp = Vec::new();
    uleb(&mut exp, 2);
    uleb(&mut exp, 4); exp.extend_from_slice(b"main"); exp.push(0x00); uleb(&mut exp, func_base as u64); // func index = #imports + 0
    uleb(&mut exp, 6); exp.extend_from_slice(b"memory"); exp.push(0x02); uleb(&mut exp, 0);

    let mut code = Vec::new();
    uleb(&mut code, funcs.len() as u64);
    for f in funcs { code.extend_from_slice(&compile_func(f, &field_index, nfields, &strings, func_base)?); }

    let mut out = Vec::new();
    out.extend_from_slice(b"\0asm");
    out.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
    section(&mut out, 1, &types);
    section(&mut out, 2, &imports);
    section(&mut out, 3, &funct);
    section(&mut out, 5, &mem);
    section(&mut out, 6, &glob);
    section(&mut out, 7, &exp);
    section(&mut out, 10, &code);
    // Data section (id 11): one active segment for the string blob at STR_DATA.
    if !str_blob.is_empty() {
        let mut data = Vec::new();
        uleb(&mut data, 1); // one segment
        data.push(0x00); // active, memory 0
        data.push(OP_I32_CONST); sleb(&mut data, STR_DATA as i64); data.push(OP_END); // offset expr
        uleb(&mut data, str_blob.len() as u64);
        data.extend_from_slice(&str_blob);
        section(&mut out, 11, &data);
    }
    Ok(out)
}

// `Ty` unused import guard
const _: Option<Ty> = None;
const _: u8 = OP_DROP;
const _: u8 = OP_I32_ADD;
const _: u8 = OP_I32_SUB;
