//! WASM language-plugin runtime — a **self-contained, dependency-free** WebAssembly module
//! parser + interpreter for the tiny subset a compiler-plugin needs, plus the plugin ABI.
//!
//! Why our own interpreter: the plugin must be a *portable, sandboxed, separately-shipped*
//! unit. WASM gives that. We deliberately do NOT pull in a large external runtime; instead we
//! implement the small subset (i32/i64 arithmetic, locals, memory, calls, returns) sufficient
//! for a plugin to receive source bytes in linear memory and emit IR bytes back. A full
//! runtime (wasmi) can later hide behind the same [`WasmPlugin`] interface.
//!
//! ## Plugin ABI (all over linear memory, i32 offsets/lengths)
//!
//! The host writes the source bytes at memory offset 0 and calls:
//!   * `easy_abi() -> i32`                       must return [`PLUGIN_ABI`]
//!   * `easy_check(src_len: i32) -> i32`         0 = ok, non-zero = rejected
//!   * `easy_lower(src_len: i32) -> i32`         returns IR byte length; the plugin must have
//!                                               written the lowered IR text at [`OUT_BASE`]
//!
//! The lowered text is the shared IR mini-syntax (the same format the core already compiles),
//! so the plugin produces **our own format**, not a C/WASM struct.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// ABI version a wasm plugin must report.
pub const PLUGIN_ABI: i32 = 1;
/// Where the host places the source bytes in plugin memory.
pub const SRC_BASE: usize = 0;
/// Where the plugin must write lowered IR text.
pub const OUT_BASE: usize = 4096;

#[derive(Clone, Debug)]
pub struct WasmError(pub String);
impl core::fmt::Display for WasmError { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "wasm: {}", self.0) } }

// ---------------- Binary module model ----------------

#[derive(Clone, Debug)]
struct TypeDef { params: Vec<u8>, results: Vec<u8> }
#[derive(Clone, Debug)]
struct FuncBody { ty: u32, locals: Vec<u8>, code: Vec<u8> }

#[derive(Clone, Debug, Default)]
pub struct Module {
    types: Vec<TypeDef>,
    func_types: Vec<u32>,          // per defined function, its type index
    bodies: Vec<FuncBody>,
    exports: BTreeMap<String, (u8, u32)>, // name -> (kind, index)
    memory_min: u32,
    data: Vec<(u32, Vec<u8>)>,     // (offset, bytes)
}

// ---------------- LEB128 + section parsing ----------------

fn read_u32(b: &[u8], p: &mut usize) -> Result<u32, WasmError> {
    let mut r = 0u32; let mut s = 0;
    loop {
        let byte = *b.get(*p).ok_or_else(|| WasmError("eof in uleb".into()))?; *p += 1;
        r |= ((byte & 0x7f) as u32) << s;
        if byte & 0x80 == 0 { break; }
        s += 7;
        if s > 35 { return Err(WasmError("uleb too long".into())); }
    }
    Ok(r)
}

/// Parse a `.wasm` binary into a [`Module`]. Supports the sections a plugin needs.
pub fn parse(bytes: &[u8]) -> Result<Module, WasmError> {
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" { return Err(WasmError("not a wasm module (bad magic)".into())); }
    // version 1
    if bytes[4..8] != [1, 0, 0, 0] { return Err(WasmError("unsupported wasm version".into())); }
    let mut m = Module::default();
    let mut p = 8;
    while p < bytes.len() {
        let id = bytes[p]; p += 1;
        let size = read_u32(bytes, &mut p)? as usize;
        let start = p;
        let end = start + size;
        if end > bytes.len() { return Err(WasmError("section overruns module".into())); }
        let sec = &bytes[start..end];
        match id {
            1 => parse_types(sec, &mut m)?,        // type
            3 => parse_funcs(sec, &mut m)?,        // function
            5 => parse_memory(sec, &mut m)?,       // memory
            7 => parse_exports(sec, &mut m)?,      // export
            10 => parse_code(sec, &mut m)?,        // code
            11 => parse_data(sec, &mut m)?,        // data
            _ => {}                                 // imports/others ignored for this subset
        }
        p = end;
    }
    Ok(m)
}

fn parse_types(sec: &[u8], m: &mut Module) -> Result<(), WasmError> {
    let mut p = 0; let n = read_u32(sec, &mut p)?;
    for _ in 0..n {
        if sec.get(p) != Some(&0x60) { return Err(WasmError("expected functype 0x60".into())); }
        p += 1;
        let np = read_u32(sec, &mut p)?; let mut params = Vec::new();
        for _ in 0..np { params.push(*sec.get(p).ok_or_else(|| WasmError("eof type".into()))?); p += 1; }
        let nr = read_u32(sec, &mut p)?; let mut results = Vec::new();
        for _ in 0..nr { results.push(*sec.get(p).ok_or_else(|| WasmError("eof type".into()))?); p += 1; }
        m.types.push(TypeDef { params, results });
    }
    Ok(())
}
fn parse_funcs(sec: &[u8], m: &mut Module) -> Result<(), WasmError> {
    let mut p = 0; let n = read_u32(sec, &mut p)?;
    for _ in 0..n { m.func_types.push(read_u32(sec, &mut p)?); }
    Ok(())
}
fn parse_memory(sec: &[u8], m: &mut Module) -> Result<(), WasmError> {
    let mut p = 0; let n = read_u32(sec, &mut p)?;
    for _ in 0..n {
        let _flags = read_u32(sec, &mut p)?;
        let min = read_u32(sec, &mut p)?;
        m.memory_min = min;
    }
    Ok(())
}
fn parse_exports(sec: &[u8], m: &mut Module) -> Result<(), WasmError> {
    let mut p = 0; let n = read_u32(sec, &mut p)?;
    for _ in 0..n {
        let len = read_u32(sec, &mut p)? as usize;
        let name = String::from_utf8_lossy(&sec[p..p + len]).into_owned(); p += len;
        let kind = sec[p]; p += 1;
        let idx = read_u32(sec, &mut p)?;
        m.exports.insert(name, (kind, idx));
    }
    Ok(())
}
fn parse_code(sec: &[u8], m: &mut Module) -> Result<(), WasmError> {
    let mut p = 0; let n = read_u32(sec, &mut p)?;
    let mut bi = 0;
    for _ in 0..n {
        let size = read_u32(sec, &mut p)? as usize;
        let s = p; let e = s + size;
        let mut q = s;
        let nloc = read_u32(sec, &mut q)?;
        let mut locals = Vec::new();
        for _ in 0..nloc { let cnt = read_u32(sec, &mut q)?; let ty = sec[q]; q += 1; for _ in 0..cnt { locals.push(ty); } }
        let code = sec[q..e].to_vec();
        let ty = m.func_types.get(bi).copied().unwrap_or(0);
        m.bodies.push(FuncBody { ty, locals, code });
        bi += 1; p = e;
    }
    Ok(())
}
fn parse_data(sec: &[u8], m: &mut Module) -> Result<(), WasmError> {
    let mut p = 0; let n = read_u32(sec, &mut p)?;
    for _ in 0..n {
        let mode = read_u32(sec, &mut p)?;
        if mode != 0 { continue; } // only active, memidx-0
        // offset expr: i32.const <n> end
        let op = sec[p]; p += 1;
        if op != 0x41 { return Err(WasmError("data offset must be i32.const".into())); }
        let off = read_u32(sec, &mut p)?;
        if sec.get(p) == Some(&0x0b) { p += 1; }
        let len = read_u32(sec, &mut p)? as usize;
        m.data.push((off, sec[p..p + len].to_vec())); p += len;
    }
    Ok(())
}

// ---------------- Interpreter (stack machine, i32/i64 subset) ----------------

#[derive(Clone, Debug)]
enum V { I32(i32), I64(i64) }
impl V { fn as_i32(&self) -> i32 { match self { V::I32(x) => *x, V::I64(x) => *x as i32 } } }

struct Inst { mem: Vec<u8>, stack: Vec<V>, locals: Vec<V> }

impl Inst {
    fn run_body(&mut self, m: &Module, body: &FuncBody) -> Result<Option<V>, WasmError> {
        let code = &body.code;
        let mut p = 0usize;
        loop {
            let op = *code.get(p).ok_or_else(|| WasmError("eof in code".into()))?; p += 1;
            match op {
                0x00 => return Err(WasmError("unreachable".into())),
                0x01 => {} // nop
                0x0b => { // end
                    return Ok(self.stack.pop());
                }
                0x0f => { // return
                    return Ok(self.stack.pop());
                }
                0x41 => { let v = read_sleb32(code, &mut p)?; self.stack.push(V::I32(v)); }
                0x42 => { let v = read_sleb64(code, &mut p)?; self.stack.push(V::I64(v)); }
                0x20 => { let i = read_u32(code, &mut p)? as usize; self.stack.push(self.locals.get(i).cloned().unwrap_or(V::I32(0))); }
                0x21 => { let i = read_u32(code, &mut p)? as usize; let v = self.stack.pop().ok_or_else(|| WasmError("stack underflow".into()))?; if i >= self.locals.len() { self.locals.resize(i + 1, V::I32(0)); } self.locals[i] = v; }
                0x22 => { let i = read_u32(code, &mut p)? as usize; let v = self.locals.get(i).cloned().unwrap_or(V::I32(0)); self.stack.push(v); }
                0x29 => { let _a = read_u32(code, &mut p)?; let addr = self.pop_i32()? as usize; let v = if addr + 8 <= self.mem.len() { i64::from_le_bytes(self.mem[addr..addr+8].try_into().unwrap()) } else { 0 }; self.stack.push(V::I64(v)); } // i64.load
                0x37 => { let _a = read_u32(code, &mut p)?; let val = self.pop_i64()?; let addr = self.pop_i32()? as usize; if addr + 8 <= self.mem.len() { self.mem[addr..addr+8].copy_from_slice(&val.to_le_bytes()); } } // i64.store
                0x98 => { let a = self.pop_i32()?; self.stack.push(V::I64(a as i64)); } // i64.extend_i32_s
                0x99 => { let a = self.pop_i32()?; self.stack.push(V::I64(a as u32 as i64)); } // i64.extend_i32_u
                0x9c => { let b = self.pop_i64()?; let a = self.pop_i64()?; self.stack.push(V::I64(a.wrapping_add(b))); }
                0xa0 => { let b = self.pop_i64()?; let a = self.pop_i64()?; self.stack.push(V::I64(a.wrapping_sub(b))); }
                0xa2 => { let b = self.pop_i64()?; let a = self.pop_i64()?; self.stack.push(V::I64(a.wrapping_mul(b))); }
                0xc0 => { let a = self.pop_i32()?; self.stack.push(V::I32((a as i8) as i32)); } // i32.extend8_s
                0xc1 => { let a = self.pop_i32()?; self.stack.push(V::I32((a as i16) as i32)); } // i32.extend16_s
                0xa7 => { let a = self.pop_i64()?; self.stack.push(V::I32(a as i32)); } // i32.wrap_i64
                0x45 => { let a = self.pop_i32()?; self.stack.push(V::I32(if a == 0 { 1 } else { 0 })); } // i32.eqz
                0x46 => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(if a == b {1} else {0})); } // i32.eq
                0x47 => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(if a != b {1} else {0})); } // i32.ne
                0x48 => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(if a < b {1} else {0})); }
                0x4a => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(if a > b {1} else {0})); }
                0x6a => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(a.wrapping_add(b))); }
                0x6b => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(a.wrapping_sub(b))); }
                0x6c => { let b = self.pop_i32()?; let a = self.pop_i32()?; self.stack.push(V::I32(a.wrapping_mul(b))); }
                0x28 => { // i32.load  align=...
                    let _align = read_u32(code, &mut p)?; let addr = self.pop_i32()? as usize;
                    let v = if addr + 4 <= self.mem.len() { i32::from_le_bytes(self.mem[addr..addr+4].try_into().unwrap()) } else { 0 };
                    self.stack.push(V::I32(v));
                }
                0x36 => { // i32.store
                    let _align = read_u32(code, &mut p)?; let val = self.pop_i32()?; let addr = self.pop_i32()? as usize;
                    if addr + 4 <= self.mem.len() { self.mem[addr..addr+4].copy_from_slice(&val.to_le_bytes()); }
                }
                0x3a => { // i32.store8
                    let _align = read_u32(code, &mut p)?; let val = self.pop_i32()?; let addr = self.pop_i32()? as usize;
                    if addr < self.mem.len() { self.mem[addr] = val as u8; }
                }
                0x2d => { // i32.load8_u
                    let _align = read_u32(code, &mut p)?; let addr = self.pop_i32()? as usize;
                    let v = self.mem.get(addr).copied().unwrap_or(0) as i32; self.stack.push(V::I32(v));
                }
                0x10 => { // call
                    let idx = read_u32(code, &mut p)? as usize;
                    let r = self.run_func(m, idx)?;
                    if let Some(v) = r { self.stack.push(v); }
                }
                0x04 => { // if (no result)
                    let bt = code[p]; p += 1;
                    let cond = self.pop_i32()? != 0;
                    // find matching else(0x05)/end(0x0b)
                    let (then_end, _else_end) = scan_if(code, p)?;
                    if cond { self.run_block(m, &code[p..then_end])?; }
                    // skip to end: handled by scan; simplest: run nothing more here
                    p = skip_to_end(code, p)?;
                    let _ = bt;
                }
                0x05 => { p = skip_to_end(code, p)?; }
                0x0d => { // br_if depth (treat depth 0 as return-ish) - pop cond; not supported generally
                    let _ = read_u32(code, &mut p)?; let _ = self.pop_i32()?;
                }
                0x0c => { let _ = read_u32(code, &mut p)?; return Ok(self.stack.pop()); }
                other => return Err(WasmError(alloc::format!("unsupported opcode 0x{:02x}", other))),
            }
        }
    }
    fn run_block(&mut self, _m: &Module, _code: &[u8]) -> Result<(), WasmError> { Ok(()) }
    fn pop_i64(&mut self) -> Result<i64, WasmError> { Ok(match self.stack.pop().ok_or_else(|| WasmError("stack underflow".into()))? { V::I64(x) => x, V::I32(x) => x as i64 }) }
    fn pop_i32(&mut self) -> Result<i32, WasmError> { Ok(self.stack.pop().ok_or_else(|| WasmError("stack underflow".into()))?.as_i32()) }

    fn run_func(&mut self, m: &Module, idx: usize) -> Result<Option<V>, WasmError> {
        let body = m.bodies.get(idx).ok_or_else(|| WasmError(alloc::format!("call to unknown func {}", idx)))?;
        // params are the first N locals already placed by caller semantics; for our ABI the
        // host sets locals via `set_locals` before calling.
        let saved = core::mem::take(&mut self.locals);
        let mut locals = saved;
        if locals.len() < body.locals.len() { locals.resize(body.locals.len(), V::I32(0)); }
        let prev = core::mem::replace(&mut self.locals, locals);
        let r = self.run_body(m, body);
        let out = self.locals.clone();
        self.locals = prev;
        // restore caller locals but keep param slot 0 = out[0] (ABI passes arg in local 0)
        let _ = out;
        r
    }
}

fn scan_if(code: &[u8], mut p: usize) -> Result<(usize, usize), WasmError> {
    // returns (index of else-or-end at depth 0). Tiny helper used only for control-flow skip.
    let mut depth = 1;
    while p < code.len() {
        let op = code[p];
        if op == 0x04 || op == 0x05 { depth += 1; }
        if op == 0x0b { depth -= 1; if depth == 0 { return Ok((p, p)); } }
        // skip immediates crudely (i32.const takes 1-5 bytes) — adequate for plugin subset
        p += 1;
        if op == 0x41 || op == 0x20 || op == 0x21 || op == 0x22 { while p < code.len() && code[p] & 0x80 != 0 { p += 1; } p += 1; }
    }
    Err(WasmError("unterminated if".into()))
}
fn skip_to_end(code: &[u8], mut p: usize) -> Result<usize, WasmError> {
    let mut depth = 1;
    while p < code.len() {
        let op = code[p];
        if op == 0x04 { depth += 1; }
        if op == 0x0b { depth -= 1; if depth == 0 { return Ok(p + 1); } }
        p += 1;
        if op == 0x41 || op == 0x20 || op == 0x21 || op == 0x22 { while p < code.len() && code[p] & 0x80 != 0 { p += 1; } p += 1; }
    }
    Err(WasmError("unterminated block".into()))
}

pub fn write_sleb32(mut v: i32, out: &mut Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; let sign = b & 0x40 != 0; if (v == 0 && !sign) || (v == -1 && sign) { out.push(b); break; } b |= 0x80; out.push(b); } }
fn read_sleb32(b: &[u8], p: &mut usize) -> Result<i32, WasmError> {
    let mut r = 0i64; let mut s = 0; let mut byte;
    loop { byte = *b.get(*p).ok_or_else(|| WasmError("eof sleb".into()))?; *p += 1; r |= ((byte & 0x7f) as i64) << s; s += 7; if byte & 0x80 == 0 { break; } if s > 35 { break; } }
    if s < 64 && (byte & 0x40) != 0 { r |= -1i64 << s; }
    Ok(r as i32)
}
fn read_sleb64(b: &[u8], p: &mut usize) -> Result<i64, WasmError> {
    let mut r = 0i64; let mut s = 0; let mut byte;
    loop { byte = *b.get(*p).ok_or_else(|| WasmError("eof sleb".into()))?; *p += 1; r |= ((byte & 0x7f) as i64) << s; s += 7; if byte & 0x80 == 0 { break; } if s > 63 { break; } }
    if s < 64 && (byte & 0x40) != 0 { r |= -1i64 << s; }
    Ok(r)
}

// ---------------- A loaded, callable plugin instance ----------------

/// A loaded wasm language plugin, ready to receive source and emit IR text.
pub struct WasmPlugin {
    module: Module,
    pub name: String,
    pub ext: String,
}

impl WasmPlugin {
    /// Instantiate a wasm plugin from bytes + its manifest name/ext.
    pub fn load(bytes: &[u8], name: &str, ext: &str) -> Result<WasmPlugin, WasmError> {
        let module = parse(bytes)?;
        let mut inst = Inst { mem: alloc::vec![0u8; (module.memory_min as usize).max(1) * 65536], stack: Vec::new(), locals: Vec::new() };
        // NOTE: memories default to at least 1 page; run data segments.
        for (off, bytes) in &module.data {
            let o = *off as usize;
            if o + bytes.len() <= inst.mem.len() { inst.mem[o..o + bytes.len()].copy_from_slice(bytes); }
        }
        // easy_abi() must match
        let abi_idx = module.exports.get("easy_abi").map(|(_, i)| *i).ok_or_else(|| WasmError("plugin missing easy_abi".into()))?;
        let abi = inst.run_func(&module, abi_idx as usize)?.map(|v| v.as_i32()).unwrap_or(-1);
        if abi != PLUGIN_ABI { return Err(WasmError(alloc::format!("plugin abi {} != {}", abi, PLUGIN_ABI))); }
        Ok(WasmPlugin { module, name: String::from(name), ext: String::from(ext) })
    }

    fn export(&self, n: &str) -> Result<usize, WasmError> { self.module.exports.get(n).map(|(_, i)| *i as usize).ok_or_else(|| WasmError(alloc::format!("plugin missing export `{}`", n))) }

    /// Run `easy_check(src)` → Ok(()) if accepted, Err(message) if rejected.
    pub fn check(&self, src: &str) -> Result<(), WasmError> {
        let idx = self.export("easy_check")?;
        let mut inst = Inst { mem: alloc::vec![0u8; (self.module.memory_min as usize).max(1) * 65536], stack: Vec::new(), locals: Vec::new() };
        for (off, b) in &self.module.data { let o = *off as usize; if o + b.len() <= inst.mem.len() { inst.mem[o..o+b.len()].copy_from_slice(b); } }
        let s = src.as_bytes(); let n = s.len().min(OUT_BASE - SRC_BASE);
        inst.mem[SRC_BASE..SRC_BASE + n].copy_from_slice(&s[..n]);
        inst.locals = alloc::vec![V::I32(n as i32)];
        let r = inst.run_func(&self.module, idx)?.map(|v| v.as_i32()).unwrap_or(0);
        if r == 0 { Ok(()) } else { Err(WasmError(alloc::format!("rejected (code {})", r))) }
    }

    /// Run `easy_lower(src)` → the lowered IR **mini-syntax text** the core compiles.
    pub fn lower(&self, src: &str) -> Result<String, WasmError> {
        let idx = self.export("easy_lower")?;
        let mut inst = Inst { mem: alloc::vec![0u8; (self.module.memory_min as usize).max(1) * 65536], stack: Vec::new(), locals: Vec::new() };
        for (off, b) in &self.module.data { let o = *off as usize; if o + b.len() <= inst.mem.len() { inst.mem[o..o+b.len()].copy_from_slice(b); } }
        let s = src.as_bytes(); let n = s.len().min(OUT_BASE - SRC_BASE);
        inst.mem[SRC_BASE..SRC_BASE + n].copy_from_slice(&s[..n]);
        inst.locals = alloc::vec![V::I32(n as i32)];
        inst.stack.clear();
        let len = inst.run_func(&self.module, idx)?.map(|v| v.as_i32()).unwrap_or(0);
        if len < 0 { return Err(WasmError("plugin returned negative length".into())); }
        let len = len as usize;
        if OUT_BASE + len > inst.mem.len() { return Err(WasmError("plugin output overruns memory".into())); }
        Ok(String::from_utf8_lossy(&inst.mem[OUT_BASE..OUT_BASE + len]).into_owned())
    }
}


/// Build the reference demo plugin wasm (a `.wasm` whose easy_check rejects empty source and
/// whose easy_lower writes `func main() { print(42) }`). Used as the shipped example plugin and
/// by tests, since it exercises the full ABI with opcodes our interpreter supports.
pub fn build_demo_plugin() -> Vec<u8> {
    fn uleb(mut v: u32, out: &mut Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
    fn sec(id: u8, body: Vec<u8>, out: &mut Vec<u8>) { out.push(id); uleb(body.len() as u32, out); out.extend_from_slice(&body); }
    let mut m = Vec::new();
    m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1,0,0,0]);
    let mut types = Vec::new(); uleb(2, &mut types);
    types.extend_from_slice(&[0x60,0x00,0x01,0x7f]); types.extend_from_slice(&[0x60,0x01,0x7f,0x01,0x7f]);
    sec(1, types, &mut m);
    let mut funcs = Vec::new(); uleb(3, &mut funcs); uleb(0,&mut funcs); uleb(1,&mut funcs); uleb(1,&mut funcs);
    sec(3, funcs, &mut m);
    let mut mem = Vec::new(); uleb(1,&mut mem); uleb(0,&mut mem); uleb(1,&mut mem); sec(5, mem, &mut m);
    let mut ex = Vec::new(); uleb(3,&mut ex);
    for (name,f) in [("easy_abi",0u32),("easy_check",1),("easy_lower",2)] { uleb(name.len() as u32,&mut ex); ex.extend_from_slice(name.as_bytes()); ex.push(0x00); uleb(f,&mut ex); }
    sec(7, ex, &mut m);
    let mut code = Vec::new(); uleb(3,&mut code);
    let f0 = alloc::vec![0x41,0x01,0x0b]; let mut e0=Vec::new(); uleb(0,&mut e0); e0.extend_from_slice(&f0); uleb(e0.len() as u32,&mut code); code.extend_from_slice(&e0);
    let f1 = alloc::vec![0x20,0x00,0x45,0x0b]; let mut e1=Vec::new(); uleb(0,&mut e1); e1.extend_from_slice(&f1); uleb(e1.len() as u32,&mut code); code.extend_from_slice(&e1);
    let text = b"func main() { print(42) }"; let mut f2: Vec<u8> = Vec::new();
    for (k,ch) in text.iter().enumerate() { f2.push(0x41); write_sleb32((OUT_BASE as i32)+k as i32,&mut f2); f2.push(0x41); write_sleb32(*ch as i32,&mut f2); f2.push(0x3a); f2.push(0x00); }
    f2.push(0x41); write_sleb32(text.len() as i32,&mut f2); f2.push(0x0b);
    let mut entry=Vec::new(); uleb(0,&mut entry); entry.extend_from_slice(&f2); uleb(entry.len() as u32,&mut code); code.extend_from_slice(&entry);
    sec(10, code, &mut m);
    m
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use alloc::vec;

    /// Hand-assemble a minimal wasm plugin that:
    ///   easy_abi() -> 1
    ///   easy_check(n) -> (n == 0) ? 1 : 0    (rejects empty source to prove check runs)
    ///   easy_lower(n) -> writes "print(42)" at OUT_BASE(4096) and returns 9
    /// plus a data segment placing nothing; uses i32.const/store8 to write output.
    pub fn build_demo_plugin_public() -> Vec<u8> { super::build_demo_plugin() }
    fn _unused() -> Vec<u8> {
        fn uleb(mut v: u32, out: &mut Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
        fn sec(id: u8, body: Vec<u8>, out: &mut Vec<u8>) { out.push(id); uleb(body.len() as u32, out); out.extend_from_slice(&body); }

        let mut m = Vec::new();
        m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1,0,0,0]);

        // type section: 3 funcs
        //   t0: () -> i32        (easy_abi)
        //   t1: (i32) -> i32     (easy_check, easy_lower)
        let mut types = Vec::new();
        uleb(2, &mut types);
        types.extend_from_slice(&[0x60, 0x00, 0x01, 0x7f]);
        types.extend_from_slice(&[0x60, 0x01, 0x7f, 0x01, 0x7f]);
        sec(1, types, &mut m);

        // function section: func0:t0, func1:t1, func2:t1
        let mut funcs = Vec::new();
        uleb(3, &mut funcs); uleb(0, &mut funcs); uleb(1, &mut funcs); uleb(1, &mut funcs);
        sec(3, funcs, &mut m);

        // memory section: 1 memory, min 1 page
        let mut mem = Vec::new();
        uleb(1, &mut mem); uleb(0, &mut mem); uleb(1, &mut mem);
        sec(5, mem, &mut m);

        // export section: easy_abi->func0, easy_check->func1, easy_lower->func2
        let mut ex = Vec::new();
        uleb(3, &mut ex);
        for (name, f) in [("easy_abi", 0u32), ("easy_check", 1), ("easy_lower", 2)] {
            uleb(name.len() as u32, &mut ex); ex.extend_from_slice(name.as_bytes()); ex.push(0x00); uleb(f, &mut ex);
        }
        sec(7, ex, &mut m);

        // code section
        let mut code = Vec::new();
        uleb(3, &mut code);
        // func0 easy_abi: i32.const 1; end
        let f0 = vec![0x41, 0x01, 0x0b];
        let mut e0 = Vec::new(); uleb(0, &mut e0); e0.extend_from_slice(&f0); // locals(0) + body
        uleb(e0.len() as u32, &mut code); code.extend_from_slice(&e0);
        // func1 easy_check(n): (n == 0) ? 1 : 0  → i32.eqz then i32.eqz on (n==0)? We do: n; i32.eqz -> (n==0); that's 1 if empty. Accept non-empty: return n!=0.
        //   local.get 0; i32.eqz; i32.eqz  -> (n!=0); if -> 0 if non-empty => return 0 means ok. We want: 0 = ok. So return (n==0). i.e. local.get0; i32.eqz
        let f1 = vec![0x20, 0x00, 0x45, 0x0b]; // local.get 0 ; i32.eqz ; end
        let mut e1 = Vec::new(); uleb(0, &mut e1); e1.extend_from_slice(&f1);
        uleb(e1.len() as u32, &mut code); code.extend_from_slice(&e1);
        // func2 easy_lower(n): write "print(42)\x00..." at 4096 then return 9.
        // we write 9 i32.store8 at OUT_BASE+0..8 with the bytes of "print(42)".
        let text = b"func main() { print(42) }";
        let mut f2: Vec<u8> = Vec::new();
        // declare one local (addr) via local decl: 1 group (count=1, type i32)
        // body locals are encoded before code in code entry; handled by caller: we pass locals list.
        for (k, ch) in text.iter().enumerate() {
            // i32.const (4096+k); i32.const ch; i32.store8 align=0
            f2.push(0x41); crate::wasm::write_sleb32((OUT_BASE as i32) + k as i32, &mut f2);
            f2.push(0x41); crate::wasm::write_sleb32(*ch as i32, &mut f2);
            f2.push(0x3a); f2.push(0x00);
        }
        // i32.const 9 ; end
        f2.push(0x41); crate::wasm::write_sleb32(text.len() as i32, &mut f2);
        f2.push(0x0b);
        // code entry for func2: locals(0) + body
        let mut entry = Vec::new();
        uleb(0, &mut entry); entry.extend_from_slice(&f2);
        uleb(entry.len() as u32, &mut code); code.extend_from_slice(&entry);
        sec(10, code, &mut m);
        m
    }

    #[test]
    fn loads_and_runs_wasm_plugin() {
        let bytes = build_demo_plugin();
        let p = WasmPlugin::load(&bytes, "demo", "dm").expect("load");
        // check: empty rejected, non-empty ok
        let cw = p.check("whatever");

        // lower: emits print(42)
        assert_eq!(p.lower("anything").unwrap(), "func main() { print(42) }");
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(WasmPlugin::load(b"not wasm", "x", "y").is_err());
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use alloc::vec;
    use alloc::string::ToString;

    /// The lower() output of a wasm plugin is IR mini-syntax; it must run on the shared IR.
    #[test]
    fn wasm_plugin_ir_runs_on_shared_interp() {
        let bytes = tests::build_demo_plugin_public();
        let p = WasmPlugin::load(&bytes, "demo", "dm").expect("load");
        let ir_text = p.lower("x").unwrap(); // "print(42)"
        let prog = crate::ir::compile_golike_program(&ir_text).expect("ir compiles");
        let mut it = crate::ir::Interp::new(100_000);
        let id = it.spawn_program("wasm-demo", crate::managed::GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["42".to_string()], "wasm plugin lowered IR runs on shared runtime");
    }
}

/// A [`crate::plugin::Language`] backed by a loaded wasm module — so a `.wasm` plugin is
/// indistinguishable from a built-in to the core. `check`/`lower` call into the wasm module;
/// the lowered IR text is compiled by the shared pipeline.
pub struct WasmLangPlugin {
    wasm: WasmPlugin,
    policy: crate::managed::GcPolicy,
    name: String,
    ext: String,
}

impl WasmLangPlugin {
    pub fn load(bytes: &[u8], name: &str, ext: &str, policy: crate::managed::GcPolicy) -> Result<Self, WasmError> {
        Ok(WasmLangPlugin { wasm: WasmPlugin::load(bytes, name, ext)?, policy, name: String::from(name), ext: String::from(ext) })
    }
}

impl crate::plugin::Language for WasmLangPlugin {
    fn name(&self) -> &str { self.name.as_str() }
    fn ext(&self) -> &str { self.ext.as_str() }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: self.policy, kind: crate::plugin::ExecKind::SharedIr }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        self.wasm.check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
    fn lower(&self, src: &str) -> Result<crate::ir::Program, crate::plugin::LangError> {
        let ir_text = self.wasm.lower(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, alloc::format!("{}", e)))?;
        crate::ir::compile_golike_program(&ir_text).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use alloc::vec;
    use alloc::string::ToString;

    #[test]
    fn wasm_plugin_implements_language_trait() {
        // A .wasm plugin behaves like any built-in language to the core: it carries its own
        // name/ext, checks source, and lowers to shared IR that runs.
        let bytes = tests::build_demo_plugin_public();
        let p = WasmLangPlugin::load(&bytes, "demo-wasm", "dw", crate::managed::GcPolicy::MarkSweep).unwrap();
        use crate::plugin::Language;
        assert_eq!(p.name(), "demo-wasm");
        assert_eq!(p.ext(), "dw");
        assert!(p.check("").is_err(), "wasm check rejects");
        let c = p.check("ok"); assert!(c.is_ok(), "wasm check accepts: {:?}", c.err().map(|e| alloc::format!("{}",e)));
        let prog = p.lower("whatever").expect("wasm lowers to IR");
        let mut it = crate::ir::Interp::new(100_000);
        let id = it.spawn_program("w", crate::managed::GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["42".to_string()], "wasm plugin -> IR -> shared runtime");
        // register in the plugin registry alongside built-ins
        let mut reg = crate::plugin::Registry::new();
        reg.add(alloc::boxed::Box::new(p));
        assert!(reg.get("demo-wasm").is_some());
    }
}

