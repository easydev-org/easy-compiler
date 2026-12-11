//! Opal — the Python-like, bytecode-interpreted language of the easy family.
//!
//! A **stack-based bytecode VM** with **user functions** and a **cooperative
//! async/await scheduler** (the Python-asyncio model): `async fn` are coroutines,
//! `spawn(f())` schedules one as a task, and `await h` suspends the current task
//! until task `h` completes, letting other ready tasks run (single-threaded event
//! loop, round-robin). This is stackless-style cooperative concurrency at the
//! language level — no OS threads, no syscalls; blocking work goes through the
//! `Host` (e.g. net) and is the runtime's concern.
//!
//! Value model (`Val`): Int · Bool · Str · List · Dict. Containers are **handles into
//! the shared `managed::Heap`** (one heap per Nodule domain, driven by the domain's
//! `GcPolicy`), so `b = a` aliases and the SAME collector that serves the other
//! managed languages reclaims Opal objects — no private Rc/RefCell graph.
//!
//! ```opal
//! async fn worker(tag) {
//!   print(tag)          # runs as a scheduled task
//! }
//! let h = spawn(worker("A"))
//! await h               # run the event loop until worker finishes
//! ```
//! Builtins: len/print/str/int + host net (connect/send/recv_line/close).
//! Control: if/elif/else, while, functions, async/await/spawn.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use crate::managed::{GcPolicy, Handle, Heap};
use crate::nodule::Nodule;

// ---------------- dynamic values ----------------
#[derive(Clone)]
pub enum Val {
    Int(i64),
    Bool(bool),
    /// A heap-managed UTF-8 string (payload [len:u64][bytes]) — STR_TAG object.
    Str(Handle),
    /// A heap-managed list: index into the owning domain's `managed::Heap`.
    List(Handle),
    /// A heap-managed dict: index into the owning domain's `managed::Heap`.
    Dict(Handle),
    /// A heap-managed immutable tuple: index into the owning domain's `managed::Heap`.
    Tuple(Handle),
    /// Result<T,E> — the family's ONE error channel (Opal has no exceptions).
    Result { ok: bool, val: alloc::boxed::Box<Val> },
    /// A suspended generator: the index of its task in `Vm::tasks`.
    Gen(usize),
}

impl Val {
    // Containers are opaque handles; all structural operations go through the heap.
    pub fn truthy(&self, h: &Heap) -> bool {
        match self {
            Val::Int(v) => *v != 0,
            Val::Bool(b) => *b,
            Val::Str(hd) => !heap_str(h, *hd).is_empty(),
            Val::List(x) => !opal_list(h, *x).is_empty(),
            Val::Tuple(x) => !opal_list(h, *x).is_empty(),
            Val::Dict(x) => !opal_dict(h, *x).is_empty(),
            Val::Result { .. } => true,
            Val::Gen(_) => true,
        }
    }
    pub fn eq(&self, other: &Val, h: &Heap) -> bool {
        match (self, other) {
            (Val::Int(a), Val::Int(b)) => a == b,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Int(a), Val::Bool(b)) | (Val::Bool(b), Val::Int(a)) => (*a != 0) == *b,
            (Val::Str(a), Val::Str(b)) => a == b || heap_str(h, *a) == heap_str(h, *b),
            (Val::List(a), Val::List(b)) => {
                if a == b { return true; }
                let (x, y) = (opal_list(h, *a), opal_list(h, *b));
                x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| a.eq(b, h))
            }
            (Val::Tuple(a), Val::Tuple(b)) => {
                if a == b { return true; }
                let (x, y) = (opal_list(h, *a), opal_list(h, *b));
                x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| a.eq(b, h))
            }
            (Val::Dict(a), Val::Dict(b)) => {
                if a == b { return true; }
                let (x, y) = (opal_dict(h, *a), opal_dict(h, *b));
                x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| k.eq(k2, h) && v.eq(v2, h)))
            }
            (Val::Result { ok: a, val: av }, Val::Result { ok: b, val: bv }) => a == b && av.eq(bv, h),
            (Val::Gen(a), Val::Gen(b)) => a == b,
            _ => false,
        }
    }
    pub fn display(&self, h: &Heap) -> String {
        match self {
            Val::Int(v) => format!("{}", v),
            Val::Bool(b) => (if *b { "True" } else { "False" }).to_string(),
            Val::Str(hd) => heap_str(h, *hd),
            Val::List(x) => { let it: Vec<String> = opal_list(h, *x).into_iter().map(|v| v.repr(h)).collect(); format!("[{}]", it.join(", ")) }
            Val::Tuple(x) => { let it: Vec<String> = opal_list(h, *x).into_iter().map(|v| v.repr(h)).collect(); if it.len()==1 { format!("({},)", it[0]) } else { format!("({})", it.join(", ")) } }
            Val::Dict(x) => { let it: Vec<String> = opal_dict(h, *x).into_iter().map(|(k, v)| format!("{}: {}", k.repr(h), v.repr(h))).collect(); format!("{{{}}}", it.join(", ")) }
            Val::Result { ok, val } => if *ok { format!("Ok({})", val.repr(h)) } else { format!("Err({})", val.repr(h)) },
            Val::Gen(t) => format!("gen#{}", t),
        }
    }
    /// Coerce to i64 for slice bounds (Int direct; Bool 0/1; else 0).
    pub fn as_int_compat(&self) -> i64 { match self { Val::Int(v) => *v, Val::Bool(b) => *b as i64, _ => 0 } }
    pub fn repr(&self, h: &Heap) -> String { match self { Val::Str(hd) => format!("\"{}\"", heap_str(h, *hd)), o => o.display(h) } }
    pub fn type_name(&self) -> &'static str {
        match self { Val::Int(_) => "int", Val::Bool(_) => "bool", Val::Str(_) => "str", Val::List(_) => "list", Val::Dict(_) => "dict", Val::Result { .. } => "result", Val::Gen(_) => "generator", Val::Tuple(_) => "tuple" }
    }
}

// ---- Opal container encoding on the shared heap ----
// Both lists and dicts serialize a `Vec<Val>` into `Obj.data`; child handles are the
// referenced container handles so the collector traces them. Format:
//   list:  [count:u32][ (tag:u8, payload)... ]
//   dict:  [count:u32][ (key,val)... ]  where each nested Val is (tag:u8, payload)
//   scalar payload: Int/Bool = 8 bytes LE; Str = [u32 len][utf8].
// This keeps Opal objects inside the ordinary managed heap (one collector per heap).
#[allow(dead_code)] const VTAG_LIST: u32 = crate::managed::tags::LIST;
#[allow(dead_code)] const VTAG_DICT: u32 = crate::managed::tags::DICT;
#[allow(dead_code)] const VTAG_TUPLE: u32 = crate::managed::tags::TUPLE;

#[allow(dead_code)]
fn write_val(buf: &mut Vec<u8>, v: &Val) {
    match v {
        Val::Int(i) => { buf.push(0); buf.extend_from_slice(&i.to_le_bytes()); }
        Val::Bool(b) => { buf.push(1); buf.push(*b as u8); }
        Val::Str(h) => { buf.push(2); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
        Val::List(h) => { buf.push(3); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
        Val::Dict(h) => { buf.push(4); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
        Val::Result { ok, val } => { buf.push(5); buf.push(*ok as u8); write_val(buf, val); }
        Val::Gen(t) => { buf.push(6); buf.extend_from_slice(&(*t as u64).to_le_bytes()); }
        Val::Tuple(h) => { buf.push(7); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
    }
}
fn read_u32(b: &[u8], p: usize) -> u32 { u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) }
fn read_u64(b: &[u8], p: usize) -> u64 { u64::from_le_bytes(b[p..p + 8].try_into().unwrap()) }
fn read_val(b: &[u8], p: &mut usize) -> Val {
    let tag = b[*p]; *p += 1;
    match tag {
        0 => { let v = i64::from_le_bytes(b[*p..*p + 8].try_into().unwrap()); *p += 8; Val::Int(v) }
        1 => { let v = b[*p] != 0; *p += 1; Val::Bool(v) }
        2 => { let h = read_u64(b, *p) as usize; *p += 8; Val::Str(Handle(h)) }
        3 => { let h = read_u64(b, *p) as usize; *p += 8; Val::List(Handle(h)) }
        4 => { let h = read_u64(b, *p) as usize; *p += 8; Val::Dict(Handle(h)) }
        6 => { let t = read_u64(b, *p) as usize; *p += 8; Val::Gen(t) }
        7 => { let h = read_u64(b, *p) as usize; *p += 8; Val::Tuple(Handle(h)) }
        _ => { let ok = b[*p] != 0; *p += 1; let v = read_val(b, p); Val::Result { ok, val: alloc::boxed::Box::new(v) } }
    }
}
#[allow(dead_code)]
fn container_children(items: &[Val]) -> Vec<Handle> {
    let mut out = Vec::new();
    for v in items {
        match v { Val::List(h) | Val::Dict(h) | Val::Str(h) | Val::Tuple(h) => out.push(*h), Val::Result { val, .. } => { if let Val::List(h) | Val::Dict(h) | Val::Str(h) | Val::Tuple(h) = &**val { out.push(*h); } }, _ => {} }
    }
    out
}
/// Materialize a list object as a `Vec<Val>` from the heap.

fn heap_str(h: &Heap, hd: Handle) -> String {
    match h.get(hd) {
        Some(o) => {
            if o.data.len() < 8 { return String::new(); }
            let n = u64::from_le_bytes(o.data[0..8].try_into().unwrap()) as usize;
            let end = (8 + n).min(o.data.len());
            String::from_utf8_lossy(&o.data[8..end]).into_owned()
        }
        None => String::new(),
    }
}
fn opal_list(h: &Heap, hd: Handle) -> Vec<Val> {
    match h.get(hd) { Some(o) => decode_seq(&o.data), None => Vec::new() }
}
fn opal_dict(h: &Heap, hd: Handle) -> Vec<(Val, Val)> {
    match h.get(hd) { Some(o) => { let flat = decode_seq(&o.data); flat.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect() }, None => Vec::new() }
}
fn decode_seq(data: &[u8]) -> Vec<Val> {
    if data.len() < 4 { return Vec::new(); }
    let n = read_u32(data, 0) as usize;
    let mut p = 4; let mut out = Vec::with_capacity(n);
    for _ in 0..n { if p >= data.len() { break; } out.push(read_val(data, &mut p)); }
    out
}
#[allow(dead_code)]
fn encode_list(items: &[Val]) -> Vec<u8> {
    let mut b = Vec::new(); b.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for v in items { write_val(&mut b, v); }
    b
}
#[allow(dead_code)]
fn encode_dict(pairs: &[(Val, Val)]) -> Vec<u8> {
    let mut b = Vec::new(); // count in *values* = 2*pairs, decoded as chunks(2)
    b.extend_from_slice(&((pairs.len() * 2) as u32).to_le_bytes());
    for (k, v) in pairs { write_val(&mut b, k); write_val(&mut b, v); }
    b
}
/// Replace a list object's contents in place (same handle).
#[allow(dead_code)]
fn opal_list_set(nod: &mut Nodule, dom: usize, hd: Handle, items: &[Val]) {
    let data = encode_list(items); let kids = container_children(items);
    nod.set_obj(dom, hd, data, kids);
}
#[allow(dead_code)]
fn opal_dict_set(nod: &mut Nodule, dom: usize, hd: Handle, pairs: &[(Val, Val)]) {
    let data = encode_dict(pairs);
    let mut flat = Vec::with_capacity(pairs.len() * 2);
    for (k, v) in pairs { flat.push(k.clone()); flat.push(v.clone()); }
    let kids = container_children(&flat);
    nod.set_obj(dom, hd, data, kids);
}
// ---------------- bytecode ----------------
#[derive(Clone, Debug)]
pub enum Instr {
    PushInt(i64),
    PushBool(bool),
    PushStr(String),
    List(usize),
    Dict(usize),
    Load(u16),
    Store(u16),
    IndexGet,
    IndexSet,
    /// slice: pop end, start (i64; MIN=omitted start, MAX=omitted end), container; push sub-slice
    Slice,
    /// str.format: pop args-list, then fmt string; push formatted string
    StrFormat,
    /// dict.get(key, default): pop key, default, dict; push value or default.
    DictGet,
    Add, Sub, Mul, Div, Rem, Pow, FloorDiv,
    Eq, Ne, Lt, Gt, Le, Ge,
    Neg, Not, And, Or,
    Jmp(u32),
    Jz(u32),
    /// Short-circuit helper: peek TOS. If falsey, jump (keeping TOS as the result);
    /// if truthy, pop TOS and fall through. Used for `a and b` (result is an operand).
    JzKeep(u32),
    /// Short-circuit helper: peek TOS. If truthy, jump (keeping TOS as the result);
    /// if falsey, pop TOS and fall through. Used for `a or b`.
    JnzKeep(u32),
    /// call user function `idx` with `argc` args (args are on the stack).
    CallUser(u16, u8),
    /// create a generator from user fn `idx` with `argc` args; push Val::Gen.
    GenNew(u16, u8),
    /// advance the generator Val::Gen on top of stack: push (value, 1) or (0, 0) at end.
    GenNext,
    /// return the top of stack to the caller.
    Return,
    /// spawn task for the user fn whose index is popped + argc args; push handle.
    Spawn(u8),
    /// await the handle on top of stack: suspend until that task completes, push result.
    Await,
    /// cooperative yield: return to the scheduler (task stays Ready, re-queued).
    Yield,
    Call(OpalBuiltin),
    Call2(OpalBuiltin),
    Call3(OpalBuiltin),
    Pop,
    Print,
    Halt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpalBuiltin { Len, Str, Int, NetConnect, NetSend, NetRecvLine, NetClose, NetTryRecv, IsOk, IsErr, Unwrap, UnwrapErr, SendTo, RecvFrom, ListAppend, ListPop, DictKeys, DictValues, Contains, Upper, Lower, Strip, Find, StartsWith, EndsWith, Split, Replace, DictItems, Range, Sum, Min, Max, Abs, Sorted, Enumerate, Zip, Expect, Copy, TypeOf, Join, DictPop, DictUpdate, SetDefault, Any, All, SetNew, SetAdd, SetUnion, SetIntersection, SetDifference, TupleNew, ListIndex, ListCount, Reversed, OkNew, ErrNew, UnwrapOr, OkVal, ErrVal, MapOk, MapErr, AndThen }

/// Host services an embedding provides (the interpreted language's "stdlib host").
pub trait Host {
    fn net_connect(&mut self, port: i64) -> i64;
    fn net_send(&mut self, fd: i64, msg: &str) -> i64;
    fn net_recv_line(&mut self, fd: i64) -> String;
    fn net_close(&mut self, fd: i64) -> i64;
    /// NON-BLOCKING: return Some(line) if a full line is ready, None if not yet.
    fn net_try_recv_line(&mut self, fd: i64) -> Option<String>;
}
pub struct NoHost;
impl Host for NoHost {
    fn net_connect(&mut self, _p: i64) -> i64 { -1 }
    fn net_send(&mut self, _f: i64, _m: &str) -> i64 { -1 }
    fn net_recv_line(&mut self, _f: i64) -> String { String::new() }
    fn net_close(&mut self, _f: i64) -> i64 { -1 }
    fn net_try_recv_line(&mut self, _f: i64) -> Option<String> { None }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OpalError {
    Lex(String),
    Parse(String),
    Runtime(String),
}

// ---------------- lexer ----------------
#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Int(i64),
    Str(String),
    /// f-string payload: raw inner text with {expr} holes (lexed after the prefix).
    FStr(String),
    Ident(String),
    Let, If, Else, Elif, While, For, In, Break, Continue, And, Or, Not, Print, True, False, Len,
    Fn, Class, Async, Await, Spawn, Return, Yield,
    Plus, Minus, Star, Slash, Percent, StarStar, SlashSlash,
    EqEq, Ne, Lt, Gt, Le, Ge, Assign,
    LParen, RParen, LBrace, RBrace,
    LBracket, RBracket,
    Comma, Colon, Dot,
}

fn lex(src: &str) -> Result<Vec<Tok>, OpalError> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'#' => { while i < b.len() && b[i] != b'\n' { i += 1; } }
            b'+' => { out.push(Tok::Plus); i += 1; }
            b'*' if i + 1 < b.len() && b[i + 1] == b'*' => { out.push(Tok::StarStar); i += 2; }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => { out.push(Tok::SlashSlash); i += 2; }
            b'*' => { out.push(Tok::Star); i += 1; }
            b'/' => { out.push(Tok::Slash); i += 1; }
            b'%' => { out.push(Tok::Percent); i += 1; }
            b'(' => { out.push(Tok::LParen); i += 1; }
            b')' => { out.push(Tok::RParen); i += 1; }
            b'[' => { out.push(Tok::LBracket); i += 1; }
            b']' => { out.push(Tok::RBracket); i += 1; }
            b'{' => { out.push(Tok::LBrace); i += 1; }
            b'}' => { out.push(Tok::RBrace); i += 1; }
            b',' => { out.push(Tok::Comma); i += 1; }
            b':' => { out.push(Tok::Colon); i += 1; }
            b'.' => { out.push(Tok::Dot); i += 1; }
            b'-' => { out.push(Tok::Minus); i += 1; }
            b'=' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::EqEq); i += 2; }
            b'=' => { out.push(Tok::Assign); i += 1; }
            b'!' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ne); i += 2; }
            b'<' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Le); i += 2; }
            b'>' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ge); i += 2; }
            b'<' => { out.push(Tok::Lt); i += 1; }
            b'>' => { out.push(Tok::Gt); i += 1; }
            b'"' | b'\'' => {
                let q = c; i += 1; let s = i;
                while i < b.len() && b[i] != q { if b[i] == b'\\' && i + 1 < b.len() { i += 1; } i += 1; }
                out.push(Tok::Str(unescape(core::str::from_utf8(&b[s..i]).unwrap_or(""))));
                i += 1;
            }
            b'0'..=b'9' => {
                let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                out.push(Tok::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| OpalError::Lex("bad int".into()))?));
            }
            b'f' if i + 1 < b.len() && (b[i+1] == b'"' || b[i+1] == b'\'') => {
                let q = b[i+1]; i += 2; let s = i;
                let mut depth = 0i32;   // track { } so quotes inside holes don't close
                while i < b.len() {
                    if b[i] == b'\\' && i + 1 < b.len() { i += 2; continue; }
                    if b[i] == b'{' { depth += 1; i += 1; continue; }
                    if b[i] == b'}' { if depth > 0 { depth -= 1; } i += 1; continue; }
                    if b[i] == q && depth == 0 { break; }
                    i += 1;
                }
                let raw = core::str::from_utf8(&b[s..i]).unwrap_or("");
                out.push(Tok::FStr(raw.to_string()));
                i += 1;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "let" => Tok::Let, "if" => Tok::If, "else" => Tok::Else, "elif" => Tok::Elif,
                    "while" => Tok::While, "for" => Tok::For, "in" => Tok::In,
                    "break" => Tok::Break, "continue" => Tok::Continue,
                    "and" => Tok::And, "or" => Tok::Or, "not" => Tok::Not,
                    "print" => Tok::Print, "len" => Tok::Len,
                    "fn" | "def" => Tok::Fn, "class" => Tok::Class, "async" => Tok::Async, "await" => Tok::Await,
                    "spawn" => Tok::Spawn, "return" => Tok::Return, "yield" => Tok::Yield,
                    "true" | "True" => Tok::True, "false" | "False" => Tok::False,
                    _ => Tok::Ident(w.to_string()),
                });
            }
            _ => return Err(OpalError::Lex(format!("unexpected byte 0x{:02x}", c))),
        }
    }
    Ok(out)
}

fn unescape(s: &str) -> String {
    let mut o = String::new(); let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' { match it.next() { Some('n') => o.push('\n'), Some('t') => o.push('\t'), Some('r') => o.push('\r'), Some('\\') => o.push('\\'), Some('"') => o.push('"'), Some('\'') => o.push('\''), Some(x) => o.push(x), None => {} } }
        else { o.push(c); }
    }
    o
}

// ---------------- compiler ----------------
/// A compiled function.
#[derive(Clone, Debug)]
struct FnProto { params: usize, nslots: u16, code: Vec<Instr>, is_async: bool, is_gen: bool }

struct Compiler {
    code: Vec<Instr>,
    scopes: Vec<BTreeMap<String, u16>>,
    next_slot: u16,
    protos: Vec<FnProto>,
    /// function name -> proto index
    fns: BTreeMap<String, u16>,
    /// user-defined class names (construction `Name()` -> empty instance)
    classes: alloc::collections::BTreeSet<String>,
    /// variable name -> class name (set when `let x = Class()`), for method dispatch
    var_class: BTreeMap<String, String>,
    /// name of the most recently parsed simple variable atom (for `x.m(...)` dispatch)
    last_atom_var: Option<String>,
    /// loop context: (break jmps, continue jmps, continue target pc)
    loops: Vec<(Vec<usize>, Vec<usize>, u32)>,
}

impl Compiler {
    /// Look up an existing slot without creating one (for unpacking into known names).
    fn slots_existing(&self, name: &str) -> Option<u16> {
        for sc in self.scopes.iter().rev() { if let Some(s) = sc.get(name) { return Some(*s); } }
        None
    }
    fn slot(&mut self, name: &str) -> u16 {
        // search scopes innermost-out
        for sc in self.scopes.iter().rev() { if let Some(s) = sc.get(name) { return *s; } }
        let s = self.next_slot; self.next_slot += 1; self.scopes.last_mut().unwrap().insert(name.to_string(), s); s
    }
    fn declare(&mut self, name: &str) -> u16 {
        let s = self.next_slot; self.next_slot += 1; self.scopes.last_mut().unwrap().insert(name.to_string(), s); s
    }
    fn emit(&mut self, ins: Instr) -> usize { self.code.push(ins); self.code.len() - 1 }
    fn push_scope(&mut self) { self.scopes.push(BTreeMap::new()); }
    fn pop_scope(&mut self) { self.scopes.pop(); }
}

struct Parser { t: Vec<Tok>, i: usize }
impl Parser {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn peek2(&self) -> Option<&Tok> { self.t.get(self.i + 1) }
    fn bump(&mut self) -> Option<Tok> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat(&mut self, w: &Tok) -> Result<(), OpalError> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) } else { Err(OpalError::Parse(format!("expected {:?}, got {:?}", w, self.peek()))) }
    }
}

/// Top-level compile: collects function definitions then the main body.
fn compile_module(src: &str) -> Result<(Vec<FnProto>, Vec<Instr>, u16), OpalError> {
    let toks = lex(src)?;
    let mut p = Parser { t: toks, i: 0 };
    let mut c = Compiler { code: Vec::new(), scopes: alloc::vec![BTreeMap::new()], next_slot: 0, protos: Vec::new(), fns: BTreeMap::new(), loops: Vec::new(), classes: alloc::collections::BTreeSet::new(), var_class: BTreeMap::new(), last_atom_var: None };

    // Pass 1: parse out `[async] fn name(params) { body }` definitions (top-level).
    // We parse the whole program; function defs are split off, remaining stmts form main.
    let mut main_toks: Vec<Tok> = Vec::new();
    while p.peek().is_some() {
        let is_async = if let Some(Tok::Async) = p.peek() { p.i += 1; true } else { false };
        if let Some(Tok::Fn) = p.peek() {
            p.i += 1;
            let name = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("fn: name, got {:?}", o))) };
            p.eat(&Tok::LParen)?;
            let mut params = Vec::new();
            while p.peek() != Some(&Tok::RParen) {
                match p.bump() { Some(Tok::Ident(s)) => params.push(s), o => return Err(OpalError::Parse(format!("param, got {:?}", o))) }
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RParen)?;
            // body block
            let body = skip_block(&mut p)?;
            c.protos.push(FnProto { params: params.len(), nslots: 0, code: Vec::new(), is_async, is_gen: body_has_yield(&body) && !is_async });
            let idx = (c.protos.len() - 1) as u16;
            c.fns.insert(name.clone(), idx);
            // compile body into its own sub-compiler
            let proto_code = compile_fn_body(&params, &body, &c.fns, &c.protos)?;
            c.protos[idx as usize].code = proto_code.code;
            c.protos[idx as usize].nslots = proto_code.nslots;
            continue;
        }
        // class C { fn m(self, ...) { ... } ... }  -> record C; methods become C__m fns
        if let Some(Tok::Class) = p.peek() {
            p.i += 1;
            let cname = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("class: name, got {:?}", o))) };
            c.classes.insert(cname.clone());
            p.eat(&Tok::LBrace)?;
            // parse methods `fn m(params) { body }` until `}`
            while p.peek() != Some(&Tok::RBrace) && p.peek().is_some() {
                if let Some(Tok::Fn) = p.peek() {
                    p.i += 1;
                    let mname = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("method: name, got {:?}", o))) };
                    p.eat(&Tok::LParen)?;
                    let mut params = Vec::new();
                    while p.peek() != Some(&Tok::RParen) {
                        match p.bump() { Some(Tok::Ident(s)) => params.push(s), o => return Err(OpalError::Parse(format!("method param, got {:?}", o))) }
                        if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&Tok::RParen)?;
                    let body = skip_block(&mut p)?;
                    c.protos.push(FnProto { params: params.len(), nslots: 0, code: Vec::new(), is_async: false, is_gen: body_has_yield(&body) });
                    let idx = (c.protos.len() - 1) as u16;
                    // method registered as "C__m" (callable from `obj.m(...)` lowering)
                    c.fns.insert(alloc::format!("{}__{}", cname, mname), idx);
                    let proto_code = compile_fn_body(&params, &body, &c.fns, &c.protos)?;
                    c.protos[idx as usize].code = proto_code.code;
                    c.protos[idx as usize].nslots = proto_code.nslots;
                    continue;
                }
                p.i += 1;  // skip unexpected tokens
            }
            p.eat(&Tok::RBrace)?;
            continue;
        }
        if is_async { main_toks.push(Tok::Async); main_toks.push(Tok::Ident("async_stray".into())); continue; }
        main_toks.push(p.bump().unwrap());
    }

    // Pass 2: compile main body (with function table known).
    let mut mp = Parser { t: main_toks, i: 0 };
    let mut mc = Compiler { code: Vec::new(), scopes: alloc::vec![BTreeMap::new()], next_slot: 0, protos: c.protos.clone(), fns: c.fns.clone(), loops: Vec::new(), classes: c.classes.clone(), var_class: BTreeMap::new(), last_atom_var: None };
    while mp.peek().is_some() { stmt(&mut mp, &mut mc)?; }
    mc.code.push(Instr::PushInt(0));
    mc.code.push(Instr::Halt);
    let nslots = mc.next_slot;
    Ok((mc.protos, mc.code, nslots))
}

/// Collect a balanced `{ ... }` block's inner tokens.
/// Does a function body contain a `yield` token (making it a generator)?
/// Tokens that terminate a statement (so `yield` with no value stops before them).
fn stmt_boundary(t: Option<&Tok>) -> bool {
    matches!(t, Some(Tok::RBrace) | Some(Tok::Print) | Some(Tok::Return)
        | Some(Tok::If) | Some(Tok::While) | Some(Tok::For) | Some(Tok::Let) | Some(Tok::Yield)
        | Some(Tok::Break) | Some(Tok::Continue)) || t.is_none()
}

fn body_has_yield(body: &[Tok]) -> bool { body.iter().any(|t| matches!(t, Tok::Yield)) }

fn skip_block(p: &mut Parser) -> Result<Vec<Tok>, OpalError> {
    p.eat(&Tok::LBrace)?;
    let mut depth = 1;
    let mut out = Vec::new();
    while let Some(t) = p.bump() {
        match &t {
            Tok::LBrace => { depth += 1; out.push(t); }
            Tok::RBrace => { depth -= 1; if depth == 0 { return Ok(out); } out.push(t); }
            _ => out.push(t),
        }
    }
    Err(OpalError::Parse("unterminated block".into()))
}

struct FnCode { code: Vec<Instr>, nslots: u16 }

/// Compile a function body: params occupy slots 0..n, fresh scope.
fn compile_fn_body(params: &[String], body: &[Tok], fns: &BTreeMap<String, u16>, protos: &[FnProto]) -> Result<FnCode, OpalError> {
    let mut c = Compiler { code: Vec::new(), scopes: alloc::vec![BTreeMap::new()], next_slot: 0, protos: protos.to_vec(), fns: fns.clone(), loops: Vec::new(), classes: alloc::collections::BTreeSet::new(), var_class: BTreeMap::new(), last_atom_var: None };
    for p in params { c.declare(p); }
    let mut p = Parser { t: body.to_vec(), i: 0 };
    while p.peek().is_some() { stmt(&mut p, &mut c)?; }
    c.code.push(Instr::PushInt(0)); // implicit return 0
    c.code.push(Instr::Return);
    Ok(FnCode { code: c.code, nslots: c.next_slot })
}

fn stmt(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    match p.peek().cloned() {
        Some(Tok::Let) => {
            p.i += 1;
            let name = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("let name, got {:?}", o))) };
            // `let a, b = ...` tuple unpacking
            if matches!(p.peek(), Some(Tok::Comma)) {
                let mut targets: Vec<String> = alloc::vec![name.clone()];
                while matches!(p.peek(), Some(Tok::Comma)) {
                    p.i += 1;
                    match p.bump() { Some(Tok::Ident(t)) => targets.push(t), o => return Err(OpalError::Parse(format!("let unpack target, got {:?}", o))) }
                }
                p.eat(&Tok::Assign)?;
                expr(p, c)?;
                if matches!(p.peek(), Some(Tok::Comma)) {
                    let mut n = 1;
                    while matches!(p.peek(), Some(Tok::Comma)) { p.i += 1; expr(p, c)?; n += 1; }
                    c.emit(Instr::List(n));
                }
                let tmp = c.declare("__unpack");
                c.emit(Instr::Store(tmp));
                for (i, t) in targets.iter().enumerate() {
                    c.emit(Instr::Load(tmp));
                    c.emit(Instr::PushInt(i as i64));
                    c.emit(Instr::IndexGet);
                    let slot = match c.slots_existing(t) { Some(sl) => sl, None => c.declare(t) };
                    c.emit(Instr::Store(slot));
                }
                return Ok(());
            }
            p.eat(&Tok::Assign)?;
            // detect `let x = Class(...)` to record the variable's class for dispatch
            let cls_ctor = match (p.t.get(p.i), p.t.get(p.i + 1)) {
                (Some(Tok::Ident(cn)), Some(Tok::LParen)) if c.classes.contains(cn) => Some(cn.clone()),
                _ => None,
            };
            expr(p, c)?;
            let s = c.declare(&name);
            c.emit(Instr::Store(s));
            if let Some(cn) = cls_ctor { c.var_class.insert(name.clone(), cn); }
            Ok(())
        }
        Some(Tok::Return) => {
            p.i += 1;
            if let Some(Tok::RBrace) = p.peek() { c.emit(Instr::PushInt(0)); } else { expr(p, c)?; }
            c.emit(Instr::Return);
            Ok(())
        }
        Some(Tok::Print) if p.peek2() == Some(&Tok::LParen) => {
            p.i += 1;
            compile_print_args(p, c)?;
            c.emit(Instr::Print);
            Ok(())
        }
        Some(Tok::If) => {
            p.i += 1;
            let end = compile_if(p, c)?;
            patch_all(c, &end);
            Ok(())
        }
        Some(Tok::For) => {
            // for VAR in range(a[,b]) { body }   or   for VAR in listexpr { body }
            p.i += 1;
            let var = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("for: variable, got {:?}", o))) };
            // optional second target for `for k, v in d.items()` (destructure each pair)
            let var2: Option<String> = if matches!(p.peek(), Some(Tok::Comma)) {
                p.i += 1;
                match p.bump() { Some(Tok::Ident(s)) => Some(s), o => return Err(OpalError::Parse(format!("for: second variable, got {:?}", o))) }
            } else { None };
            p.eat(&Tok::In)?;
            // Is it range(...)?
            let is_range = matches!(p.peek(), Some(Tok::Ident(n)) if n == "range") && var2.is_none();
            if is_range {
                let vslot = c.declare(&var);
                let etmp = c.declare("__for_end");
                p.i += 1; p.eat(&Tok::LParen)?;
                expr(p, c)?;
                let has_two = matches!(p.peek(), Some(Tok::Comma));
                if has_two {
                    p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?;
                    c.emit(Instr::Store(etmp));
                    c.emit(Instr::Store(vslot));
                } else {
                    p.eat(&Tok::RParen)?;
                    c.emit(Instr::Store(etmp));
                    c.emit(Instr::PushInt(0)); c.emit(Instr::Store(vslot));
                }
                let head = c.code.len() as u32;
                c.emit(Instr::Load(vslot));
                c.emit(Instr::Load(etmp));
                c.emit(Instr::Lt);
                let jz = c.emit(Instr::Jz(0));
                c.loops.push((Vec::new(), Vec::new(), 0));
                c.push_scope(); p.eat(&Tok::LBrace)?;
                while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                p.eat(&Tok::RBrace)?; c.pop_scope();
                let inc_pc = c.code.len() as u32;
                c.emit(Instr::Load(vslot)); c.emit(Instr::PushInt(1)); c.emit(Instr::Add); c.emit(Instr::Store(vslot));
                c.emit(Instr::Jmp(head));
                let else_start = c.code.len() as u32;
                if let Some(Tok::Else) = p.peek() {
                    p.i += 1;
                    c.push_scope(); p.eat(&Tok::LBrace)?;
                    while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                    p.eat(&Tok::RBrace)?; c.pop_scope();
                }
                let end = c.code.len() as u32;
                let (breaks, conts, _) = c.loops.pop().unwrap();
                for j in breaks { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
                for j in conts { if let Instr::Jmp(t) = &mut c.code[j] { *t = inc_pc; } }
                if let Instr::Jz(t) = &mut c.code[jz] { *t = else_start; }
                Ok(())
            } else {
                // Is the iterable a generator call `genname(...)`? Then iterate lazily.
                let is_gen_iter = matches!(p.peek(), Some(Tok::Ident(n)) if c.protos.get(*c.fns.get(n).unwrap_or(&u16::MAX) as usize).map(|pp| pp.is_gen).unwrap_or(false))
                    && matches!(p.t.get(p.i + 1), Some(Tok::LParen));
                if is_gen_iter {
                    // g = genname(args); loop { (v, ok)=GenNext(g); if !ok break; VAR=v; body }
                    let gslot = c.declare("__for_gen");
                    expr(p, c)?; c.emit(Instr::Store(gslot));
                    let vslot = c.declare(&var);
                    let okslot = c.declare("__for_genok");
                    let head = c.code.len() as u32;
                    c.emit(Instr::Load(gslot)); c.emit(Instr::GenNext);   // value, ok
                    c.emit(Instr::Store(okslot));                          // pop ok -> value on stack
                    c.emit(Instr::Store(vslot));                           // pop value -> var
                    c.emit(Instr::Load(okslot));
                    let jz = c.emit(Instr::Jz(0));
                    c.loops.push((Vec::new(), Vec::new(), 0));
                    c.push_scope(); p.eat(&Tok::LBrace)?;
                    while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                    p.eat(&Tok::RBrace)?; c.pop_scope();
                    let inc_pc = c.code.len() as u32;
                    c.emit(Instr::Jmp(head));
                    let else_start = c.code.len() as u32;
                    if let Some(Tok::Else) = p.peek() {
                        p.i += 1;
                        c.push_scope(); p.eat(&Tok::LBrace)?;
                        while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                        p.eat(&Tok::RBrace)?; c.pop_scope();
                    }
                    let end = c.code.len() as u32;
                    let (breaks, conts, _) = c.loops.pop().unwrap();
                    for j in breaks { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
                    for j in conts { if let Instr::Jmp(t) = &mut c.code[j] { *t = inc_pc; } }
                    if let Instr::Jz(t) = &mut c.code[jz] { *t = else_start; }
                    return Ok(());
                }
                // for VAR in <listexpr>: iterate elements
                let lslot = c.declare("__for_list");
                let islot = c.declare("__for_i");
                expr(p, c)?; c.emit(Instr::Store(lslot));
                c.emit(Instr::PushInt(0)); c.emit(Instr::Store(islot));
                let vslot = c.declare(&var);
                let v2slot = var2.as_ref().map(|n| c.declare(n));
                let head = c.code.len() as u32;
                // i < len(list)
                c.emit(Instr::Load(islot));
                c.emit(Instr::Load(lslot)); c.emit(Instr::Call(OpalBuiltin::Len));
                c.emit(Instr::Lt);
                let jz = c.emit(Instr::Jz(0));
                if let Some(v2) = v2slot {
                    // destructure: pair = list[i]; var = pair[0]; var2 = pair[1]
                    let pslot = c.declare("__for_pair");
                    c.emit(Instr::Load(lslot)); c.emit(Instr::Load(islot)); c.emit(Instr::IndexGet); c.emit(Instr::Store(pslot));
                    c.emit(Instr::Load(pslot)); c.emit(Instr::PushInt(0)); c.emit(Instr::IndexGet); c.emit(Instr::Store(vslot));
                    c.emit(Instr::Load(pslot)); c.emit(Instr::PushInt(1)); c.emit(Instr::IndexGet); c.emit(Instr::Store(v2));
                } else {
                    // var = list[i]
                    c.emit(Instr::Load(lslot)); c.emit(Instr::Load(islot)); c.emit(Instr::IndexGet); c.emit(Instr::Store(vslot));
                }
                c.loops.push((Vec::new(), Vec::new(), 0));
                c.push_scope(); p.eat(&Tok::LBrace)?;
                while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                p.eat(&Tok::RBrace)?; c.pop_scope();
                let inc_pc = c.code.len() as u32;
                c.emit(Instr::Load(islot)); c.emit(Instr::PushInt(1)); c.emit(Instr::Add); c.emit(Instr::Store(islot));
                c.emit(Instr::Jmp(head));
                let else_start = c.code.len() as u32;
                if let Some(Tok::Else) = p.peek() {
                    p.i += 1;
                    c.push_scope(); p.eat(&Tok::LBrace)?;
                    while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                    p.eat(&Tok::RBrace)?; c.pop_scope();
                }
                let end = c.code.len() as u32;
                let (breaks, conts, _) = c.loops.pop().unwrap();
                for j in breaks { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
                for j in conts { if let Instr::Jmp(t) = &mut c.code[j] { *t = inc_pc; } }
                if let Instr::Jz(t) = &mut c.code[jz] { *t = else_start; }
                Ok(())
            }
        }
        Some(Tok::Break) => {
            p.i += 1;
            let j = c.emit(Instr::Jmp(0));
            if let Some(ctx) = c.loops.last_mut() { ctx.0.push(j); }
            Ok(())
        }
        Some(Tok::Continue) => {
            p.i += 1;
            let j = c.emit(Instr::Jmp(0));
            if let Some(ctx) = c.loops.last_mut() { ctx.1.push(j); }
            Ok(())
        }
        Some(Tok::While) => {
            p.i += 1;
            let head = c.code.len() as u32;
            expr(p, c)?;
            let jz = c.emit(Instr::Jz(0));   // normal exit -> else_start
            c.loops.push((Vec::new(), Vec::new(), head));
            c.push_scope();
            p.eat(&Tok::LBrace)?;
            while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
            p.eat(&Tok::RBrace)?;
            c.pop_scope();
            c.emit(Instr::Jmp(head));
            // optional `else { ... }`: runs on normal completion, skipped on break.
            let else_start = c.code.len() as u32;
            if let Some(Tok::Else) = p.peek() {
                p.i += 1;
                c.push_scope(); p.eat(&Tok::LBrace)?;
                while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
                p.eat(&Tok::RBrace)?; c.pop_scope();
            }
            let end = c.code.len() as u32;
            let (breaks, conts, _) = c.loops.pop().unwrap();
            for j in breaks { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }  // break skips else
            for j in conts { if let Instr::Jmp(t) = &mut c.code[j] { *t = head; } }
            if let Instr::Jz(t) = &mut c.code[jz] { *t = else_start; }
            Ok(())
        }
        Some(Tok::Ident(name)) => {
            // attribute assignment `name.attr = expr` -> name["attr"] = expr
            if matches!(p.peek2(), Some(Tok::Dot)) {
                // peek: Ident Dot Ident Assign  (not a method call `(`)
                let is_attr_assign = matches!(p.t.get(p.i + 3), Some(Tok::Assign));
                if is_attr_assign {
                    let attr = match p.t.get(p.i + 2) { Some(Tok::Ident(a)) => a.clone(), _ => String::new() };
                    let s = c.slot(&name);
                    c.emit(Instr::Load(s));
                    c.emit(Instr::PushStr(attr));
                    // advance past name . attr =
                    p.i += 4;
                    expr(p, c)?;
                    c.emit(Instr::IndexSet);
                    c.emit(Instr::Pop);
                    return Ok(());
                }
            }
            // call statement `f(...)` or method statement `x.m(...)`
            if matches!(p.peek2(), Some(Tok::LParen)) || matches!(p.peek2(), Some(Tok::Dot)) {
                expr(p, c)?; c.emit(Instr::Pop); return Ok(());
            }
            p.i += 1;
            // multiple assignment / tuple unpacking: `a, b = RHS` (or `a, b = b, a`)
            if matches!(p.peek(), Some(Tok::Comma)) {
                let mut targets: Vec<String> = alloc::vec![name.clone()];
                while matches!(p.peek(), Some(Tok::Comma)) {
                    p.i += 1;
                    match p.bump() { Some(Tok::Ident(t)) => targets.push(t), o => return Err(OpalError::Parse(format!("unpack target, got {:?}", o))) }
                }
                p.eat(&Tok::Assign)?;
                // RHS: if comma-separated, build a tuple list; else a single expr (list/pair).
                expr(p, c)?;
                if matches!(p.peek(), Some(Tok::Comma)) {
                    let mut n = 1;
                    while matches!(p.peek(), Some(Tok::Comma)) { p.i += 1; expr(p, c)?; n += 1; }
                    c.emit(Instr::List(n));
                }
                // evaluate RHS fully into a temp (so swaps see original values), then unpack.
                let tmp = c.declare("__unpack");
                c.emit(Instr::Store(tmp));
                for (i, t) in targets.iter().enumerate() {
                    c.emit(Instr::Load(tmp));
                    c.emit(Instr::PushInt(i as i64));
                    c.emit(Instr::IndexGet);
                    // declare if new, else reuse existing slot
                    let slot = match c.slots_existing(t) { Some(sl) => sl, None => c.declare(t) };
                    c.emit(Instr::Store(slot));
                }
                return Ok(());
            }
            if let Some(Tok::LBracket) = p.peek() {
                let s = c.slot(&name);
                c.emit(Instr::Load(s));
                p.eat(&Tok::LBracket)?; expr(p, c)?; p.eat(&Tok::RBracket)?;
                p.eat(&Tok::Assign)?; expr(p, c)?; c.emit(Instr::IndexSet); c.emit(Instr::Pop);
                Ok(())
            } else {
                p.eat(&Tok::Assign)?; expr(p, c)?;
                let s = c.slot(&name); c.emit(Instr::Store(s)); Ok(())
            }
        }
        Some(Tok::Await) => {
            p.i += 1; expr(p, c)?; c.emit(Instr::Await); c.emit(Instr::Pop); Ok(())
        }
        Some(Tok::Yield) => {
            p.i += 1;
            // yield / yield(expr) / yield expr
            if matches!(p.peek(), Some(Tok::LParen)) {
                p.i += 1;
                if matches!(p.peek(), Some(Tok::RParen)) { c.emit(Instr::PushInt(0)); }
                else { expr(p, c)?; }
                p.eat(&Tok::RParen)?;
            } else if !matches!(p.peek(), Some(Tok::RBrace) | None) && !stmt_boundary(p.peek()) {
                expr(p, c)?;
            } else {
                c.emit(Instr::PushInt(0));
            }
            c.emit(Instr::Yield);
            Ok(())
        }
        o => Err(OpalError::Parse(format!("unexpected statement start {:?}", o))),
    }
}

fn compile_if(p: &mut Parser, c: &mut Compiler) -> Result<Vec<usize>, OpalError> {
    expr(p, c)?;
    let jz = c.emit(Instr::Jz(0));
    c.push_scope(); p.eat(&Tok::LBrace)?;
    while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
    p.eat(&Tok::RBrace)?; c.pop_scope();
    let mut end_jmps = Vec::new();
    match p.peek().cloned() {
        Some(Tok::Elif) => {
            end_jmps.push(c.emit(Instr::Jmp(0)));
            let t = c.code.len() as u32; if let Instr::Jz(x) = &mut c.code[jz] { *x = t; }
            p.i += 1; let mut more = compile_if(p, c)?; end_jmps.append(&mut more);
        }
        Some(Tok::Else) => {
            end_jmps.push(c.emit(Instr::Jmp(0)));
            let t = c.code.len() as u32; if let Instr::Jz(x) = &mut c.code[jz] { *x = t; }
            p.i += 1; c.push_scope(); p.eat(&Tok::LBrace)?;
            while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
            p.eat(&Tok::RBrace)?; c.pop_scope();
        }
        _ => { let t = c.code.len() as u32; if let Instr::Jz(x) = &mut c.code[jz] { *x = t; } }
    }
    Ok(end_jmps)
}
fn patch_all(c: &mut Compiler, jmps: &[usize]) {
    let end = c.code.len() as u32;
    for &j in jmps { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
}

fn expr(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    // or-level (then and-level, then cmp)
    p_or(p, c)
}
fn p_or(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    // short-circuit: a or b -> eval a; if truthy, result is a (skip b); else result is b.
    p_and(p, c)?;
    let mut jmps: Vec<usize> = Vec::new();
    while let Some(Tok::Or) = p.peek() {
        p.i += 1;
        jmps.push(c.emit(Instr::JnzKeep(0))); // a truthy -> keep a, jump to end
        p_and(p, c)?;                          // else evaluate b (a was popped)
    }
    if !jmps.is_empty() {
        let end = c.code.len() as u32;
        for j in jmps { if let Instr::JnzKeep(t) = &mut c.code[j] { *t = end; } }
    }
    Ok(())
}
fn p_and(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    // short-circuit: a and b -> eval a; if falsey, result is a (skip b); else result is b.
    cmp(p, c)?;
    let mut jmps: Vec<usize> = Vec::new();
    while let Some(Tok::And) = p.peek() {
        p.i += 1;
        jmps.push(c.emit(Instr::JzKeep(0)));   // a falsey -> keep a, jump to end
        cmp(p, c)?;                            // else evaluate b (a was popped)
    }
    if !jmps.is_empty() {
        let end = c.code.len() as u32;
        for j in jmps { if let Instr::JzKeep(t) = &mut c.code[j] { *t = end; } }
    }
    Ok(())
}
fn cmp(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    add(p, c)?;
    let op = match p.peek() { Some(Tok::EqEq) => Some(Instr::Eq), Some(Tok::Ne) => Some(Instr::Ne), Some(Tok::Lt) => Some(Instr::Lt), Some(Tok::Gt) => Some(Instr::Gt), Some(Tok::Le) => Some(Instr::Le), Some(Tok::Ge) => Some(Instr::Ge), _ => None };
    if let Some(ins) = op { p.i += 1; add(p, c)?; c.emit(ins); }
    Ok(())
}
fn add(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    mul(p, c)?;
    loop { let ins = match p.peek() { Some(Tok::Plus) => Instr::Add, Some(Tok::Minus) => Instr::Sub, _ => break }; p.i += 1; mul(p, c)?; c.emit(ins); }
    Ok(())
}
fn mul(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    power(p, c)?;
    loop { let ins = match p.peek() { Some(Tok::Star) => Instr::Mul, Some(Tok::Slash) => Instr::Div, Some(Tok::SlashSlash) => Instr::FloorDiv, Some(Tok::Percent) => Instr::Rem, _ => break }; p.i += 1; power(p, c)?; c.emit(ins); }
    Ok(())
}
// power: right-associative, binds tighter than unary minus on the right (Python: 2**-1).
fn power(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    unary(p, c)?;
    if let Some(Tok::StarStar) = p.peek() {
        p.i += 1;
        power(p, c)?;          // right-associative recursion (rhs may be unary/power)
        c.emit(Instr::Pow);
    }
    Ok(())
}
fn unary(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    if let Some(Tok::Minus) = p.peek() { p.i += 1; unary(p, c)?; c.emit(Instr::Neg); return Ok(()); }
    if let Some(Tok::Not) = p.peek() { p.i += 1; unary(p, c)?; c.emit(Instr::Not); return Ok(()); }
    atom(p, c)?;
    // postfix method calls: recv.method(args) — receiver value already pushed by atom.
    while let Some(Tok::Dot) = p.peek() {
        p.i += 1;
        let m = match p.bump() {
            Some(Tok::Ident(x)) => x,
            Some(Tok::Len) => String::from("len"),
            Some(Tok::Print) => String::from("print"),
            o => return Err(OpalError::Parse(format!("method name expected after '.', got {:?}", o))),
        };
        // attribute access (no call): `obj.attr` -> obj["attr"]; receiver already on stack.
        if !matches!(p.peek(), Some(Tok::LParen)) {
            // push the attribute name as a string key, then IndexGet.
            c.emit(Instr::PushStr(m.clone()));
            c.emit(Instr::IndexGet);
            continue;
        }
        p.eat(&Tok::LParen)?;
        // a user class method `obj.m(args)` -> call the generated fn `C__m` with the
        // receiver prepended as the first argument (`self`).
        if let Some(&idx) = c.fns.get(&m) {
            // Note: bare method name only matches if unambiguous; classes register "C__m",
            // so also check any class method named `m`.
            let _ = idx;
        }
        let method_fn: Option<u16> = {
            let cls = c.last_atom_var.as_ref().and_then(|v| c.var_class.get(v)).cloned();
            if let Some(cl) = cls {
                c.fns.get(&alloc::format!("{}__{}", cl, m)).copied()
                    .or_else(|| c.fns.iter().find(|(k, _)| k.ends_with(&alloc::format!("__{}", m))).map(|(_, v)| *v))
            } else {
                c.fns.iter().find(|(k, _)| k.ends_with(&alloc::format!("__{}", m))).map(|(_, v)| *v)
            }
        };
        if let Some(midx) = method_fn {
            // receiver is on stack (self); compile remaining args, then call with argc+1.
            let mut argc = 1u8;   // self
            while p.peek() != Some(&Tok::RParen) { expr(p, c)?; argc += 1; if let Some(Tok::Comma) = p.peek() { p.i += 1; } }
            p.eat(&Tok::RParen)?;
            c.emit(Instr::CallUser(midx, argc));
            continue;
        }
        match m.as_str() {
            "append" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::ListAppend)); }
            "pop"    => {
                if matches!(p.peek(), Some(Tok::RParen)) {
                    p.i += 1; c.emit(Instr::Call(OpalBuiltin::ListPop));
                } else {
                    // dict.pop(key) or dict.pop(key, default)
                    expr(p, c)?;
                    if matches!(p.peek(), Some(Tok::Comma)) {
                        p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?;
                        c.emit(Instr::Call3(OpalBuiltin::DictPop));   // receiver, key, default
                    } else {
                        p.eat(&Tok::RParen)?;
                        c.emit(Instr::Call2(OpalBuiltin::DictPop));   // receiver, key
                    }
                }
            }
            "update" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::DictUpdate)); }
            "setdefault" => { expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call3(OpalBuiltin::SetDefault)); }
            "len"    => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Len)); }
            "keys"   => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::DictKeys)); }
            "values" => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::DictValues)); }
            "items"  => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::DictItems)); }
            "contains" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::Contains)); }
            "get"    => {
                expr(p, c)?;
                if matches!(p.peek(), Some(Tok::Comma)) {
                    p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?;
                    c.emit(Instr::DictGet);
                } else {
                    p.eat(&Tok::RParen)?; c.emit(Instr::IndexGet);
                }
            }
            "upper"   => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Upper)); }
            "lower"   => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Lower)); }
            "strip"   => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Strip)); }
            "find"    => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::Find)); }
            "startswith" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::StartsWith)); }
            "endswith" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::EndsWith)); }
            "split"   => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::Split)); }
            "replace" => { expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call3(OpalBuiltin::Replace)); }
            "copy"   => { p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Copy)); }
            "join"   => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::Join)); }
            "index"  => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::ListIndex)); }
            "count"  => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::ListCount)); }
            "add"    => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::SetAdd)); }
            "union"  => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::SetUnion)); }
            "intersection" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::SetIntersection)); }
            "difference" => { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::SetDifference)); }
            "format" => {
                // receiver (fmt str) is already on the stack; collect args into a list.
                let mut n = 0;
                while p.peek() != Some(&Tok::RParen) {
                    expr(p, c)?; n += 1;
                    if matches!(p.peek(), Some(Tok::Comma)) { p.i += 1; }
                }
                p.eat(&Tok::RParen)?;
                c.emit(Instr::List(n));      // args list (on top of fmt string)
                c.emit(Instr::StrFormat);    // pops args list, then fmt; pushes result
            }
            other => return Err(OpalError::Parse(format!("unknown method '.{}'", other))),
        }
    }
    // postfix indexing / slicing: expr[...]
    loop {
        match p.peek() {
            Some(Tok::LBracket) => {
                p.i += 1;
                let has_start = !matches!(p.peek(), Some(Tok::Colon) | Some(Tok::RBracket));
                if has_start { expr(p, c)?; }
                if matches!(p.peek(), Some(Tok::Colon)) {
                    if !has_start { c.emit(Instr::PushInt(i64::MIN)); }
                    p.i += 1; // ':'
                    let has_end = !matches!(p.peek(), Some(Tok::RBracket));
                    if has_end { expr(p, c)?; } else { c.emit(Instr::PushInt(i64::MAX)); }
                    p.eat(&Tok::RBracket)?;
                    c.emit(Instr::Slice);
                } else {
                    p.eat(&Tok::RBracket)?;
                    c.emit(Instr::IndexGet);
                }
            }
            _ => break,
        }
    }
    Ok(())
}

/// Compile an f-string body: literal text + `{expr}` holes. Lowers to string
/// concatenation where each hole is inserted via the `str()` builtin. `{{`/`}}` are
/// literal braces. Emits exactly one value (a string) onto the stack.
fn compile_fstring(raw: &str, c: &mut Compiler) -> Result<(), OpalError> {
    let chars: Vec<char> = raw.chars().collect();
    let mut parts: Vec<FStringPart> = Vec::new();
    let mut lit = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '{' if i + 1 < chars.len() && chars[i + 1] == '{' => { lit.push('{'); i += 2; }
            '}' if i + 1 < chars.len() && chars[i + 1] == '}' => { lit.push('}'); i += 2; }
            '{' => {
                if !lit.is_empty() { parts.push(FStringPart::Lit(core::mem::take(&mut lit))); }
                i += 1;
                let start = i;
                let mut depth = 1i32;
                while i < chars.len() {
                    if chars[i] == '{' { depth += 1; }
                    if chars[i] == '}' { depth -= 1; if depth == 0 { break; } }
                    i += 1;
                }
                if i >= chars.len() { return Err(OpalError::Parse("unterminated f-string {".into())); }
                let expr_src: String = chars[start..i].iter().collect();
                parts.push(FStringPart::Expr(expr_src));
                i += 1; // skip '}'
            }
            ch => { lit.push(ch); i += 1; }
        }
    }
    if !lit.is_empty() { parts.push(FStringPart::Lit(lit)); }

    // Emit: fold parts with string concatenation. Start with an empty string so an
    // all-expr f-string works and the result is always a str.
    c.emit(Instr::PushStr(String::new()));
    for part in parts {
        match part {
            FStringPart::Lit(t) => { c.emit(Instr::PushStr(t)); }
            FStringPart::Expr(src) => {
                let toks = lex(&src)?;
                let mut sp = Parser { t: toks, i: 0 };
                expr(&mut sp, c)?;
                if sp.peek().is_some() { return Err(OpalError::Parse(format!("trailing tokens in f-string expr: {:?}", sp.peek()))); }
                c.emit(Instr::Call(OpalBuiltin::Str));   // str(expr)
            }
        }
        c.emit(Instr::Add);   // concat (str + str)
    }
    Ok(())
}

enum FStringPart { Lit(String), Expr(String) }

/// Compile `print(args...)`: join each arg (as str) with single spaces and emit Print.
/// Handles the statement form (leaves the args on the stack under one Print).
fn compile_print_args(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    p.eat(&Tok::LParen)?;
    if matches!(p.peek(), Some(Tok::RParen)) {
        p.i += 1;
        c.emit(Instr::PushStr(String::new()));
        return Ok(());
    }
    // First arg. Single-arg `print(x)` prints the value directly (Print renders it),
    // which keeps e.g. `print(42)` JIT-able (no stringify needed).
    expr(p, c)?;
    if !matches!(p.peek(), Some(Tok::Comma)) {
        p.eat(&Tok::RParen)?;
        return Ok(());
    }
    // Multi-arg: stringify each and join with spaces.
    c.emit(Instr::Call(OpalBuiltin::Str));
    while matches!(p.peek(), Some(Tok::Comma)) {
        p.i += 1;
        c.emit(Instr::PushStr(String::from(" ")));
        c.emit(Instr::Add);
        expr(p, c)?; c.emit(Instr::Call(OpalBuiltin::Str));
        c.emit(Instr::Add);
    }
    p.eat(&Tok::RParen)?;
    Ok(())
}

/// Lookahead: is there a top-level `for` between the current position (just after `[`)
/// and the matching `]`? Tracks bracket/paren/brace depth.
fn comprehension_ahead(p: &Parser) -> bool {
    let mut depth = 0i32;
    let mut j = p.i;
    while j < p.t.len() {
        match &p.t[j] {
            Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
            Tok::RParen | Tok::RBracket | Tok::RBrace => { if depth == 0 { return false; } depth -= 1; }
            Tok::For if depth == 0 => return true,
            _ => {}
        }
        j += 1;
    }
    false
}

/// Compile a dict comprehension `{K: V for VAR in ITER (if COND)}`. The opening `{` is
/// already consumed; consumes through `}` and leaves the accumulator dict on the stack.
/// Lowers to: acc={}; for VAR in ITER { if COND { acc[K] = V } }.
fn compile_dict_comprehension(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    // Find the top-level `for`; the K:V tokens are the slice before it.
    let pair_start = p.i;
    let mut depth = 0i32; let mut k = p.i;
    while k < p.t.len() {
        match &p.t[k] {
            Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
            Tok::RParen | Tok::RBracket | Tok::RBrace => { if depth == 0 { break; } depth -= 1; }
            Tok::For if depth == 0 => break,
            _ => {}
        }
        k += 1;
    }
    let pair_end = k;
    p.i = k + 1;                                   // skip `for`
    let var = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("dict comp: variable, got {:?}", o))) };
    p.eat(&Tok::In)?;
    // accumulator dict
    c.emit(Instr::Dict(0));
    let accslot = c.declare("__dcomp_acc");
    c.emit(Instr::Store(accslot));
    let lslot = c.declare("__dcomp_list");
    let islot = c.declare("__dcomp_i");
    expr(p, c)?; c.emit(Instr::Store(lslot));
    c.emit(Instr::PushInt(0)); c.emit(Instr::Store(islot));
    let vslot = c.declare(&var);
    let head = c.code.len() as u32;
    c.emit(Instr::Load(islot));
    c.emit(Instr::Load(lslot)); c.emit(Instr::Call(OpalBuiltin::Len));
    c.emit(Instr::Lt);
    let jz = c.emit(Instr::Jz(0));
    c.emit(Instr::Load(lslot)); c.emit(Instr::Load(islot)); c.emit(Instr::IndexGet); c.emit(Instr::Store(vslot));
    c.loops.push((Vec::new(), Vec::new(), 0));
    let mut cond_jz: Option<usize> = None;
    if matches!(p.peek(), Some(Tok::If)) {
        p.i += 1;
        expr(p, c)?;
        cond_jz = Some(c.emit(Instr::Jz(0)));
    }
    // K : V  (compile with VAR in scope). Split the pair slice at the top-level ':'.
    let pairtoks: Vec<Tok> = p.t[pair_start..pair_end].to_vec();
    let cpos = pairtoks.iter().position(|t| matches!(t, Tok::Colon))
        .ok_or_else(|| OpalError::Parse("dict comprehension needs `key: value`".into()))?;
    let mut kp = Parser { t: pairtoks[..cpos].to_vec(), i: 0 };
    let mut vp = Parser { t: pairtoks[cpos+1..].to_vec(), i: 0 };
    // acc[key] = value  -> push dict, key, value; IndexSet pops v,i,dict.
    c.emit(Instr::Load(accslot));
    expr(&mut kp, c)?;
    if kp.peek().is_some() { return Err(OpalError::Parse("dict comprehension: trailing tokens in key".into())); }
    expr(&mut vp, c)?;
    if vp.peek().is_some() { return Err(OpalError::Parse("dict comprehension: trailing tokens in value".into())); }
    c.emit(Instr::IndexSet);
    c.emit(Instr::Pop);                            // IndexSet pushes the value back; discard
    if let Some(j) = cond_jz { let here = c.code.len() as u32; if let Instr::Jz(t) = &mut c.code[j] { *t = here; } }
    let inc_pc = c.code.len() as u32;
    c.emit(Instr::Load(islot)); c.emit(Instr::PushInt(1)); c.emit(Instr::Add); c.emit(Instr::Store(islot));
    c.emit(Instr::Jmp(head));
    let end = c.code.len() as u32;
    let (breaks, conts, _) = c.loops.pop().unwrap();
    for j in breaks { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
    for j in conts { if let Instr::Jmp(t) = &mut c.code[j] { *t = inc_pc; } }
    if let Instr::Jz(t) = &mut c.code[jz] { *t = end; }
    p.eat(&Tok::RBrace)?;
    c.emit(Instr::Load(accslot));
    Ok(())
}

/// Compile a list comprehension `[EXPR for VAR in ITER (if COND)]`. The opening `[` is
/// already consumed; this consumes through `]` and leaves the accumulator list on the
/// stack. Lowers to: acc=[]; for VAR in ITER { if COND { acc.append(EXPR) } }.
fn compile_comprehension(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    // Locate the top-level `for`; the element EXPR is the token slice before it.
    let expr_start = p.i;
    let mut depth = 0i32; let mut k = p.i;
    while k < p.t.len() {
        match &p.t[k] {
            Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
            Tok::RParen | Tok::RBracket | Tok::RBrace => { if depth == 0 { break; } depth -= 1; }
            Tok::For if depth == 0 => break,
            _ => {}
        }
        k += 1;
    }
    let expr_end = k;
    p.i = k + 1;                                   // skip `for`
    let var = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("comprehension: variable, got {:?}", o))) };
    p.eat(&Tok::In)?;
    // accumulator
    c.emit(Instr::List(0));
    let accslot = c.declare("__comp_acc");
    c.emit(Instr::Store(accslot));
    // iterable setup
    let lslot = c.declare("__comp_list");
    let islot = c.declare("__comp_i");
    expr(p, c)?; c.emit(Instr::Store(lslot));
    c.emit(Instr::PushInt(0)); c.emit(Instr::Store(islot));
    let vslot = c.declare(&var);
    let head = c.code.len() as u32;
    c.emit(Instr::Load(islot));
    c.emit(Instr::Load(lslot)); c.emit(Instr::Call(OpalBuiltin::Len));
    c.emit(Instr::Lt);
    let jz = c.emit(Instr::Jz(0));
    c.emit(Instr::Load(lslot)); c.emit(Instr::Load(islot)); c.emit(Instr::IndexGet); c.emit(Instr::Store(vslot));
    // optional `if COND`
    c.loops.push((Vec::new(), Vec::new(), 0));
    let mut cond_jz: Option<usize> = None;
    if matches!(p.peek(), Some(Tok::If)) {
        p.i += 1;
        expr(p, c)?;
        cond_jz = Some(c.emit(Instr::Jz(0)));
    }
    // element EXPR with VAR in scope; stash to temp so we can order acc below value.
    let elemtoks: Vec<Tok> = p.t[expr_start..expr_end].to_vec();
    let mut ep = Parser { t: elemtoks, i: 0 };
    expr(&mut ep, c)?;
    if ep.peek().is_some() { return Err(OpalError::Parse(format!("comprehension: trailing tokens: {:?}", ep.peek()))); }
    let tmp = c.declare("__comp_val");
    c.emit(Instr::Store(tmp));                     // pop value into tmp
    c.emit(Instr::Load(accslot));                  // recv (acc)
    c.emit(Instr::Load(tmp));                      // value
    c.emit(Instr::Call2(OpalBuiltin::ListAppend)); // pops value, recv; pushes handle
    c.emit(Instr::Pop);
    if let Some(j) = cond_jz { let here = c.code.len() as u32; if let Instr::Jz(t) = &mut c.code[j] { *t = here; } }
    let inc_pc = c.code.len() as u32;
    c.emit(Instr::Load(islot)); c.emit(Instr::PushInt(1)); c.emit(Instr::Add); c.emit(Instr::Store(islot));
    c.emit(Instr::Jmp(head));
    let end = c.code.len() as u32;
    let (breaks, conts, _) = c.loops.pop().unwrap();
    for j in breaks { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
    for j in conts { if let Instr::Jmp(t) = &mut c.code[j] { *t = inc_pc; } }
    if let Instr::Jz(t) = &mut c.code[jz] { *t = end; }
    p.eat(&Tok::RBracket)?;
    c.emit(Instr::Load(accslot));                  // result
    Ok(())
}

fn atom(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    match p.bump() {
        Some(Tok::Int(v)) => { c.emit(Instr::PushInt(v)); Ok(()) }
        Some(Tok::Str(s)) => { c.emit(Instr::PushStr(s)); Ok(()) }
        Some(Tok::FStr(raw)) => { compile_fstring(&raw, c)?; Ok(()) }
        Some(Tok::True) => { c.emit(Instr::PushBool(true)); Ok(()) }
        Some(Tok::False) => { c.emit(Instr::PushBool(false)); Ok(()) }
        Some(Tok::LParen) => {
            // `()` empty tuple, `(e)` grouping, `(e, ...)` tuple literal.
            if matches!(p.peek(), Some(Tok::RParen)) { p.i += 1; c.emit(Instr::List(0)); c.emit(Instr::Call(OpalBuiltin::TupleNew)); return Ok(()); }
            expr(p, c)?;
            if matches!(p.peek(), Some(Tok::Comma)) {
                let mut n = 1;
                while matches!(p.peek(), Some(Tok::Comma)) {
                    p.i += 1;
                    if matches!(p.peek(), Some(Tok::RParen)) { break; }  // trailing comma
                    expr(p, c)?; n += 1;
                }
                p.eat(&Tok::RParen)?;
                c.emit(Instr::List(n));          // build list of elements
                c.emit(Instr::Call(OpalBuiltin::TupleNew));  // convert to tuple
            } else {
                p.eat(&Tok::RParen)?;            // grouping: leave single value
            }
            Ok(())
        }
        Some(Tok::Await) => { expr(p, c)?; c.emit(Instr::Await); Ok(()) }
        Some(Tok::Yield) => {
            if matches!(p.peek(), Some(Tok::LParen)) { p.i += 1; if matches!(p.peek(), Some(Tok::RParen)) { c.emit(Instr::PushInt(0)); } else { expr(p, c)?; } p.eat(&Tok::RParen)?; }
            else { c.emit(Instr::PushInt(0)); }
            c.emit(Instr::Yield); c.emit(Instr::PushInt(0)); Ok(())
        }
        Some(Tok::Spawn) => {
            p.eat(&Tok::LParen)?;
            // spawn(fnname(args...)) — we require a call form
            let fname = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("spawn expects fn call, got {:?}", o))) };
            let idx = *c.fns.get(&fname).ok_or_else(|| OpalError::Parse(format!("spawn: unknown fn {}", fname)))?;
            // Compile the argument list (we don't support spawn args in v0 → require empty)
            p.eat(&Tok::LParen)?;
            let mut argc = 0u8;
            while p.peek() != Some(&Tok::RParen) { expr(p, c)?; argc += 1; if let Some(Tok::Comma) = p.peek() { p.i += 1; } }
            p.eat(&Tok::RParen)?;
            p.eat(&Tok::RParen)?;
            c.emit(Instr::PushInt(idx as i64));  // fn index as int (before args? no) — handle in VM via Spawn
            // We push fn idx then args already pushed; use Spawn(argc) reading idx from a separate push.
            c.emit(Instr::Spawn(argc));
            Ok(())
        }
        Some(Tok::LBracket) => {
            // empty list
            if p.peek() == Some(&Tok::RBracket) { p.i += 1; c.emit(Instr::List(0)); return Ok(()); }
            // list comprehension?
            if comprehension_ahead(p) { return compile_comprehension(p, c); }
            // plain list literal
            let mut n = 0;
            loop { expr(p, c)?; n += 1; if let Some(Tok::Comma) = p.peek() { p.i += 1; if p.peek() == Some(&Tok::RBracket) { break; } } else { break; } }
            p.eat(&Tok::RBracket)?; c.emit(Instr::List(n)); Ok(())
        }
        Some(Tok::LBrace) => {
            if p.peek() == Some(&Tok::RBrace) { p.i += 1; c.emit(Instr::Dict(0)); return Ok(()); }
            if comprehension_ahead(p) { return compile_dict_comprehension(p, c); }
            let mut n = 0;
            loop { expr(p, c)?; p.eat(&Tok::Colon)?; expr(p, c)?; n += 1; if let Some(Tok::Comma) = p.peek() { p.i += 1; if p.peek() == Some(&Tok::RBrace) { break; } } else { break; } }
            p.eat(&Tok::RBrace)?; c.emit(Instr::Dict(n)); Ok(())
        }
        Some(Tok::Len) => { p.eat(&Tok::LParen)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Len)); Ok(()) }
        Some(Tok::Print) => {
            compile_print_args(p, c)?;
            c.emit(Instr::Print); c.emit(Instr::PushInt(0)); Ok(())
        }
        Some(Tok::Ident(name)) => {
            // builtin 1-arg
            if p.peek() == Some(&Tok::LParen) {
                // range(a[,b]) -> list [a..b)  (used directly and in comprehensions)
                if name == "set" {
                    p.eat(&Tok::LParen)?;
                    if matches!(p.peek(), Some(Tok::RParen)) { p.i += 1; c.emit(Instr::List(0)); }
                    else { expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::SetNew)); }
                    return Ok(());
                }
                if name == "range" {
                    p.eat(&Tok::LParen)?;
                    expr(p, c)?;
                    if matches!(p.peek(), Some(Tok::Comma)) {
                        p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?;
                        c.emit(Instr::Call2(OpalBuiltin::Range));
                    } else {
                        p.eat(&Tok::RParen)?;
                        c.emit(Instr::Call(OpalBuiltin::Range));
                    }
                    return Ok(());
                }
                match name.as_str() {
                    "str" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Str)); return Ok(()); }
                    "int" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Int)); return Ok(()); }
                    "net_connect" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetConnect)); return Ok(()); }
                    "net_close" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetClose)); return Ok(()); }
                    "net_recv_line" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetRecvLine)); return Ok(()); }
                    "net_send" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::NetSend)); return Ok(()); }
                    "is_ok" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::IsOk)); return Ok(()); }
                    "is_err" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::IsErr)); return Ok(()); }
                    "unwrap" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Unwrap)); return Ok(()); }
                    "ok" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::OkNew)); return Ok(()); }
                    "err" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::ErrNew)); return Ok(()); }
                    "ok_val" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::OkVal)); return Ok(()); }
                    "err_val" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::ErrVal)); return Ok(()); }
                    "unwrap_or" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::UnwrapOr)); return Ok(()); }
                    "map_ok" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::MapOk)); return Ok(()); }
                    "map_err" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::MapErr)); return Ok(()); }
                    "and_then" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::AndThen)); return Ok(()); }
                    "unwrap_err" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::UnwrapErr)); return Ok(()); }
                    "net_try_recv" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetTryRecv)); return Ok(()); }
                    "send" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::SendTo)); return Ok(()); }
                    "sum" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Sum)); return Ok(()); }
                    "reversed" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Reversed)); return Ok(()); }
                    "any" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Any)); return Ok(()); }
                    "all" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::All)); return Ok(()); }
                    "abs" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Abs)); return Ok(()); }
                    "type" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::TypeOf)); return Ok(()); }
                    "expect" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::Expect)); return Ok(()); }
                    "sorted" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Sorted)); return Ok(()); }
                    "enumerate" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::Enumerate)); return Ok(()); }
                    "zip" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::Zip)); return Ok(()); }
                    "min" | "max" => {
                        let is_min = name == "min";
                        p.i += 1;
                        // variadic: min(a, b, ...) -> fold with binary Min2/Max2; 1 arg -> list-min
                        let mut argc = 0;
                        expr(p, c)?; argc += 1;
                        while matches!(p.peek(), Some(Tok::Comma)) { p.i += 1; expr(p, c)?; argc += 1; }
                        p.eat(&Tok::RParen)?;
                        if argc == 1 {
                            c.emit(Instr::Call(if is_min { OpalBuiltin::Min } else { OpalBuiltin::Max }));
                        } else {
                            // fold left: ((a op b) op c) ...  using binary builtins
                            for _ in 1..argc { c.emit(Instr::Call2(if is_min { OpalBuiltin::Min } else { OpalBuiltin::Max })); }
                        }
                        return Ok(());
                    }
                    "recv" => { p.i += 1; p.eat(&Tok::RParen)?; c.emit(Instr::PushInt(0)); c.emit(Instr::Call(OpalBuiltin::RecvFrom)); return Ok(()); }
                    "next" => {
                        p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?;
                        c.emit(Instr::GenNext);                 // pushes value, then ok
                        let ok_slot = c.declare("__next_ok");
                        c.emit(Instr::Store(ok_slot));          // pop ok -> leaves value
                        return Ok(());
                    }
                    _ => {
                        // user function call
                        if c.classes.contains(&name) {
                            // Class(args...) -> a fresh instance (heap dict). Ignore ctor args for v0.
                            p.i += 1;
                            while p.peek() != Some(&Tok::RParen) { expr(p, c)?; c.emit(Instr::Pop); if let Some(Tok::Comma) = p.peek() { p.i += 1; } }
                            p.eat(&Tok::RParen)?;
                            c.emit(Instr::Dict(0));
                            return Ok(());
                        }
                        if let Some(&idx) = c.fns.get(&name) {
                            p.i += 1;
                            let mut argc = 0u8;
                            while p.peek() != Some(&Tok::RParen) { expr(p, c)?; argc += 1; if let Some(Tok::Comma) = p.peek() { p.i += 1; } }
                            p.eat(&Tok::RParen)?;
                            // A generator function returns a lazy generator on call.
                            if c.protos.get(idx as usize).map(|p| p.is_gen).unwrap_or(false) {
                                c.emit(Instr::GenNew(idx, argc));
                            } else {
                                c.emit(Instr::CallUser(idx, argc));
                            }
                            return Ok(());
                        }
                    }
                }
            }
            let s = c.slot(&name);
            c.emit(Instr::Load(s));
            c.last_atom_var = Some(name.clone());
            Ok(())
        }
        o => Err(OpalError::Parse(format!("expected expression, got {:?}", o))),
    }
}

// ---------------- VM (with cooperative task scheduler) ----------------
pub struct RunOutput { pub exit: i64, pub stdout: Vec<String> }


pub fn run(src: &str, max_steps: u64) -> Result<RunOutput, OpalError> {
    // Primary pipeline: lower Opal bytecode DIRECTLY to SSA and run on the SSA interpreter
    // (Opal-style display). Falls back to the Opal runtime only for the small remaining
    // subset the SSA lowering does not yet cover.
    if let Ok(p) = to_ssa(src) {
        if let Ok(out) = crate::ssa::Interp::run_program_opal(&p) {
            return Ok(RunOutput { stdout: out, exit: 0 });
        }
    }
    let mut h = NoHost; run_with_host(src, max_steps, &mut h)
}
pub fn run_with_host(src: &str, max_steps: u64, host: &mut dyn Host) -> Result<RunOutput, OpalError> {
    let (out, _nod, _d) = run_with_host_nodule(src, max_steps, host)?;
    Ok(out)
}

/// Run via the SHARED IR (no private VM): lower to `ir::Program`, execute on an
/// `ir::Interp` that owns a fresh Nodule, capturing output. Returns the runtime + domain
/// so GC stats can be inspected. Network builtins use `host`.
pub fn run_with_host_nodule(src: &str, max_steps: u64, host: &mut dyn Host) -> Result<(RunOutput, crate::nodule::Nodule, usize), OpalError> {
    let prog = to_ir_program(src).or_else(|_| compile_module(src).and_then(|_| Err(OpalError::Runtime("lower failed".into()))))?;
    let mut it = crate::ir::Interp::new(max_steps);
    // Borrow the caller's host for the (synchronous) run via a raw pointer; cleared by
    // the Box drop at return. This keeps `run_with_host`'s `&mut dyn Host` signature.
    let hp: *mut dyn Host = host as *mut dyn Host;
    // erase the borrow lifetime: the run is synchronous and the Box is dropped before
    // this function returns, so the pointer never outlives `host`.
    let hp_static: *mut (dyn Host + 'static) = unsafe { core::mem::transmute(hp) };
    it.host = Some(alloc::boxed::Box::new(RawHost(hp_static)));
    let d = it.spawn_program("opal", GcPolicy::RefcountCycle, prog);
    it.run().map_err(|e| OpalError::Runtime(alloc::format!("{:?}", e)))?;
    let stdout = it.output(d);
    Ok((RunOutput { stdout, exit: 0 }, it.rt, d))
}

/// Host adapter that forwards to the caller's `&mut dyn Host` via a raw pointer held
/// only for the duration of a synchronous IR run.
struct RawHost(*mut (dyn Host + 'static));
impl Host for RawHost {
    fn net_connect(&mut self, p: i64) -> i64 { unsafe { (*self.0).net_connect(p) } }
    fn net_send(&mut self, f: i64, m: &str) -> i64 { unsafe { (*self.0).net_send(f, m) } }
    fn net_recv_line(&mut self, f: i64) -> String { unsafe { (*self.0).net_recv_line(f) } }
    fn net_close(&mut self, f: i64) -> i64 { unsafe { (*self.0).net_close(f) } }
    fn net_try_recv_line(&mut self, f: i64) -> Option<String> { unsafe { (*self.0).net_try_recv_line(f) } }
}

/// Run an Opal program as a DOMAIN on the shared Nodule runtime (via shared IR).
pub fn run_on_nodule(src: &str, max_steps: u64) -> Result<(crate::nodule::Nodule, usize), OpalError> {
    let (out, nod, d) = run_with_host_nodule(src, max_steps, &mut NoHost)?;
    let _ = out;
    Ok((nod, d))
}

/// Compile `src` and run it as a domain on a caller-supplied shared runtime (shared IR).
pub fn run_source_in_nodule(src: &str, max_steps: u64, nod: &mut Nodule, dom: usize) -> Result<RunOutput, OpalError> {
    let prog = to_ir_program(src).map_err(|e| OpalError::Runtime(e))?;
    let mut it = crate::ir::Interp::new(max_steps);
    core::mem::swap(&mut it.rt, nod);
    let d = it.spawn_program_on(dom, prog);
    let r = it.run().map_err(|e| OpalError::Runtime(alloc::format!("{:?}", e)));
    let out = it.output(d);
    core::mem::swap(&mut it.rt, nod);
    r?;
    Ok(RunOutput { stdout: out, exit: 0 })
}


/// Lower an Opal program's bytecode to the SHARED `ir::Instr` program, so `--opal`
/// can reuse the same cranelift whole-program JIT as the compiled frontends. Only the
/// JIT-able subset maps 1:1; anything else makes `to_ir_program` return `Err`, and the
/// caller falls back to the Opal bytecode VM. Dynamic values travel as tagged i64 in the
/// shared JIT (int63 + heap handles), which is exactly what the JIT already supports.
pub fn to_ir_program(src: &str) -> Result<crate::ir::Program, alloc::string::String> {
    use crate::ir as IR;
    let (protos, main_code, _nslots) = compile_module(src).map_err(|e| alloc::format!("{:?}", e))?;
    // Func index 0 must be the entry; Opal protos carry user fns, main is separate.
    let main_idx = protos.len();
    // Build signature list: user fns first (indices 0..np-1), then main.
    let mut funcs: alloc::vec::Vec<IR::Func> = alloc::vec::Vec::new();
    for p in &protos { funcs.push(IR::Func { name: alloc::string::String::new(), nparams: p.params as u8, nlocals: p.nslots, code: alloc::vec::Vec::new() }); }
    funcs.push(IR::Func { name: "main".into(), nparams: 0, nlocals: _nslots, code: alloc::vec::Vec::new() });
    // lower user fn bodies (Opal CallUser idx == IR Call idx, same order)
    for (i, p) in protos.iter().enumerate() {
        funcs[i].code = lower_opal_code(&p.code, main_idx as u16)?;
    }
    funcs[main_idx].code = lower_opal_code(&main_code, main_idx as u16)?;
    // Reorder so main (entry) is function 0 (JIT requires entry == func 0), remapping calls.
    let mut order: alloc::vec::Vec<usize> = alloc::vec![main_idx];
    for i in 0..protos.len() { order.push(i); }
    let mut remap: alloc::vec::Vec<u16> = alloc::vec![0u16; funcs.len()];
    for (new_i, &old_i) in order.iter().enumerate() { remap[old_i] = new_i as u16; }
    let mut reordered: alloc::vec::Vec<IR::Func> = alloc::vec::Vec::new();
    for &old_i in &order {
        let mut f = funcs[old_i].clone();
        // remap Call targets and generator-construction targets
        for ins in f.code.iter_mut() {
            match ins {
                IR::Instr::Call(t, argc) => *ins = IR::Instr::Call(remap[*t as usize], *argc),
                IR::Instr::GenNew(t, argc) => *ins = IR::Instr::GenNew(remap[*t as usize], *argc),
                // `spawn` pushes the target func index as an int right before Spawn(argc);
                // remap that literal. (idx is always the immediately preceding PushInt.)
                _ => {}
            }
        }
        // remap Spawn target (the PushInt just before Spawn(argc))
        let n = f.code.len();
        for i in 0..n {
            if let IR::Instr::Spawn(_) = f.code[i] {
                if i > 0 {
                    if let IR::Instr::PushInt(v) = f.code[i - 1] {
                        if (v as usize) < remap.len() { f.code[i - 1] = IR::Instr::PushInt(remap[v as usize] as i64); }
                    }
                }
            }
        }
        reordered.push(f);
    }
    Ok(IR::Program { funcs: reordered })
}

/// Lower an Opal program **directly to the canonical SSA IR** (no stack IR). Supported for
/// the scalar / control-flow / container subset; generators / async / network and the
/// dynamic builtins return `Err`, and the caller falls back to Opal's own runtime.
pub fn to_ssa(src: &str) -> Result<crate::ssa::Program, alloc::string::String> {
    let (protos, main_code, nslots) = compile_module(src).map_err(|e| alloc::format!("{:?}", e))?;
    let protos_k: alloc::vec::Vec<crate::opal_ssa::Proto> = protos
        .iter()
        .map(|p| crate::opal_ssa::Proto { params: p.params, nslots: p.nslots, code: &p.code })
        .collect();
    crate::opal_ssa::lower(&main_code, nslots, &protos_k)
}

fn lower_opal_code(code: &[Instr], _main_idx: u16) -> Result<alloc::vec::Vec<crate::ir::Instr>, alloc::string::String> {
    use crate::ir::Instr as O;
    use Instr as P;
    // Pass 1: compute output size + a per-Opal-pc -> ir-pc map (Store expands 1->2).
    let mut map: alloc::vec::Vec<u32> = alloc::vec![0u32; code.len() + 1];
    let mut pc: u32 = 0;
    for (i, ins) in code.iter().enumerate() {
        map[i] = pc;
        let size: u32 = match ins {
            P::Store(_) => 2,                                   // Stash + Pop
            P::Call(OpalBuiltin::RecvFrom) => 2,                // Pop + Recv
            P::JzKeep(_) | P::JnzKeep(_) => 3,                  // Dup + Jz/Jnz + Pop
            P::Call(OpalBuiltin::TupleNew) => 1,
            P::Call(OpalBuiltin::Str) | P::Call(OpalBuiltin::Int) => 1,
            _ => 1,
        };
        pc += size;
    }
    map[code.len()] = pc;
    let rem = |t: u32| -> u32 { if (t as usize) < map.len() { map[t as usize] } else { t } };
    // Pass 2: emit with remapped jump targets.
    let mut out: alloc::vec::Vec<O> = alloc::vec::Vec::new();
    for ins in code {
        match ins {
            P::PushInt(v) => out.push(O::PushInt(*v)),
            P::PushBool(b) => out.push(O::PushBool(*b)),
            P::PushStr(s) => out.push(O::StrLit(s.clone())),
            P::Add => out.push(O::Add), P::Sub => out.push(O::Sub), P::Mul => out.push(O::Mul),
            P::Div => out.push(O::Div), P::Rem => out.push(O::Mod),
            P::Eq => out.push(O::Eq), P::Ne => out.push(O::Ne), P::Lt => out.push(O::Lt),
            P::Gt => out.push(O::Gt), P::Le => out.push(O::Le), P::Ge => out.push(O::Ge),
            P::Neg => out.push(O::Neg),
            P::Not => out.push(O::Not),
            P::And => out.push(O::And),
            P::Or => out.push(O::Or),
            P::Jmp(t) => out.push(O::Jmp(rem(*t))),
            P::Jz(t) => out.push(O::Jz(rem(*t))),
            P::JzKeep(t) => { out.push(O::Dup); out.push(O::Jz(rem(*t))); out.push(O::Pop); }
            P::JnzKeep(t) => { out.push(O::Dup); out.push(O::Jnz(rem(*t))); out.push(O::Pop); }
            P::List(n) => out.push(O::List(*n as u32)),
            P::Dict(n) => out.push(O::Dict(*n as u32)),
            P::IndexGet => out.push(O::IndexGet),
            P::IndexSet => out.push(O::IndexSet),
            P::Slice => out.push(O::Slice),
            P::Pow => out.push(O::CallB(crate::ir::B::Pow, 2)),
            P::FloorDiv => out.push(O::CallB(crate::ir::B::FloorDiv, 2)),
            P::Load(s) => out.push(O::Load(*s)),
            P::Store(s) => { out.push(O::Stash(*s)); out.push(O::Pop); }
            P::CallUser(idx, argc) => out.push(O::Call(*idx, *argc)),
            P::Return => out.push(O::Return),
            P::Print => out.push(O::Print),
            P::Halt => out.push(O::Halt),
            P::Pop => out.push(O::Pop),
            // `len(x)` on a string: VecLen dispatches on STR_TAG (char count) vs vec.
            P::Call(OpalBuiltin::Len) => out.push(O::VecLen),
            P::Call(OpalBuiltin::Str) => out.push(O::CallB(crate::ir::B::Str, 1)),
            P::Call(OpalBuiltin::Int) => out.push(O::CallB(crate::ir::B::Str, 1)), // best-effort: stringify
            // Opal send(value, to) -> SendDyn; recv() -> Recv (domain mailbox).
            P::Call2(OpalBuiltin::SendTo) => out.push(O::SendDyn),
            P::Call(OpalBuiltin::RecvFrom) => { out.push(O::Pop); out.push(O::Recv); }
            P::GenNew(idx, argc) => out.push(O::GenNew(*idx, *argc)),
            P::GenNext => out.push(O::GenNext),
            P::Yield => out.push(O::Yield),
            P::Spawn(argc) => out.push(O::Spawn(*argc)),
            P::Await => out.push(O::Await),
            // ---- shared builtins (implemented once in ir::Interp::call_builtin) ----
            P::Call(OpalBuiltin::Upper) => out.push(O::CallB(crate::ir::B::Upper, 1)),
            P::Call(OpalBuiltin::Lower) => out.push(O::CallB(crate::ir::B::Lower, 1)),
            P::Call(OpalBuiltin::Strip) => out.push(O::CallB(crate::ir::B::Strip, 1)),
            P::Call(OpalBuiltin::DictKeys) => out.push(O::CallB(crate::ir::B::Keys, 1)),
            P::Call(OpalBuiltin::DictValues) => out.push(O::CallB(crate::ir::B::Values, 1)),
            P::Call(OpalBuiltin::DictItems) => out.push(O::CallB(crate::ir::B::Items, 1)),
            P::Call(OpalBuiltin::Sum) => out.push(O::CallB(crate::ir::B::Sum, 1)),
            P::Call(OpalBuiltin::Sorted) => out.push(O::CallB(crate::ir::B::Sorted, 1)),
            P::Call(OpalBuiltin::Enumerate) => out.push(O::CallB(crate::ir::B::Enumerate, 1)),
            P::Call(OpalBuiltin::Reversed) => out.push(O::CallB(crate::ir::B::Reversed, 1)),
            P::Call(OpalBuiltin::SetNew) => out.push(O::CallB(crate::ir::B::SetNew, 1)),
            P::Call(OpalBuiltin::Copy) => out.push(O::CallB(crate::ir::B::Copy, 1)),
            P::Call(OpalBuiltin::TypeOf) => out.push(O::CallB(crate::ir::B::TypeOf, 1)),
            P::Call(OpalBuiltin::Abs) => out.push(O::CallB(crate::ir::B::Abs, 1)),
            P::Call(OpalBuiltin::ListPop) => out.push(O::CallB(crate::ir::B::Pop, 1)),
            P::Call2(OpalBuiltin::Split) => out.push(O::CallB(crate::ir::B::Split, 2)),
            P::Call2(OpalBuiltin::Join) => out.push(O::CallB(crate::ir::B::Join, 2)),
            P::Call2(OpalBuiltin::Find) => out.push(O::CallB(crate::ir::B::Find, 2)),
            P::Call2(OpalBuiltin::StartsWith) => out.push(O::CallB(crate::ir::B::StartsWith, 2)),
            P::Call2(OpalBuiltin::EndsWith) => out.push(O::CallB(crate::ir::B::EndsWith, 2)),
            P::Call(OpalBuiltin::Min) => out.push(O::CallB(crate::ir::B::MinList, 1)),
            P::Call(OpalBuiltin::Max) => out.push(O::CallB(crate::ir::B::MaxList, 1)),
            P::Call2(OpalBuiltin::Min) => out.push(O::CallB(crate::ir::B::Min, 2)),
            P::Call2(OpalBuiltin::Max) => out.push(O::CallB(crate::ir::B::Max, 2)),
            P::Call2(OpalBuiltin::Zip) => out.push(O::CallB(crate::ir::B::Zip, 2)),
            P::Call2(OpalBuiltin::SetAdd) => out.push(O::CallB(crate::ir::B::SetAdd, 2)),
            P::Call2(OpalBuiltin::SetUnion) => out.push(O::CallB(crate::ir::B::SetUnion, 2)),
            P::Call2(OpalBuiltin::SetIntersection) => out.push(O::CallB(crate::ir::B::SetIntersection, 2)),
            P::Call2(OpalBuiltin::SetDifference) => out.push(O::CallB(crate::ir::B::SetDifference, 2)),
            P::Call2(OpalBuiltin::ListCount) => out.push(O::CallB(crate::ir::B::Count, 2)),
            P::Call2(OpalBuiltin::ListAppend) => out.push(O::CallB(crate::ir::B::Append, 2)),
            P::Call2(OpalBuiltin::ListIndex) => out.push(O::CallB(crate::ir::B::ListIndexStrict, 2)),
            P::Call(OpalBuiltin::TupleNew) => out.push(O::CallB(crate::ir::B::ToTuple, 1)),
            P::Call2(OpalBuiltin::Replace) => out.push(O::CallB(crate::ir::B::Replace, 2)),
            P::Call3(OpalBuiltin::Replace) => out.push(O::CallB(crate::ir::B::Replace3, 3)),
            P::StrFormat => out.push(O::CallB(crate::ir::B::Format, 2)),
            P::Call2(OpalBuiltin::Range) => out.push(O::CallB(crate::ir::B::Range, 2)),
            P::Call(OpalBuiltin::Range) => out.push(O::CallB(crate::ir::B::Range1, 1)),
            P::Call2(OpalBuiltin::Contains) => out.push(O::CallB(crate::ir::B::Contains, 2)),
            P::Call2(OpalBuiltin::DictPop) => out.push(O::CallB(crate::ir::B::DictPop, 2)),
            P::Call3(OpalBuiltin::DictPop) => out.push(O::CallB(crate::ir::B::DictPop, 3)),
            P::Call2(OpalBuiltin::DictUpdate) => out.push(O::CallB(crate::ir::B::DictUpdate, 2)),
            P::Call3(OpalBuiltin::SetDefault) => out.push(O::CallB(crate::ir::B::SetDefault, 3)),
            P::Call(OpalBuiltin::Any) => out.push(O::CallB(crate::ir::B::Any, 1)),
            P::Call(OpalBuiltin::All) => out.push(O::CallB(crate::ir::B::All, 1)),
            P::Call(OpalBuiltin::OkNew) => out.push(O::CallB(crate::ir::B::OkNew, 1)),
            P::Call(OpalBuiltin::ErrNew) => out.push(O::CallB(crate::ir::B::ErrNew, 1)),
            P::Call(OpalBuiltin::IsOk) => out.push(O::CallB(crate::ir::B::IsOk, 1)),
            P::Call(OpalBuiltin::IsErr) => out.push(O::CallB(crate::ir::B::IsErr, 1)),
            P::Call(OpalBuiltin::Unwrap) => out.push(O::CallB(crate::ir::B::Unwrap, 1)),
            P::Call(OpalBuiltin::UnwrapErr) => out.push(O::CallB(crate::ir::B::UnwrapErr, 1)),
            P::Call(OpalBuiltin::OkVal) => out.push(O::CallB(crate::ir::B::OkVal, 1)),
            P::Call(OpalBuiltin::ErrVal) => out.push(O::CallB(crate::ir::B::ErrVal, 1)),
            P::Call2(OpalBuiltin::UnwrapOr) => out.push(O::CallB(crate::ir::B::UnwrapOr, 2)),
            P::Call2(OpalBuiltin::Expect) => out.push(O::CallB(crate::ir::B::Expect, 2)),
            P::Call2(OpalBuiltin::MapOk) => out.push(O::CallB(crate::ir::B::MapOk, 2)),
            P::Call2(OpalBuiltin::MapErr) => out.push(O::CallB(crate::ir::B::MapErr, 2)),
            P::Call2(OpalBuiltin::AndThen) => out.push(O::CallB(crate::ir::B::AndThen, 2)),
            P::Call(OpalBuiltin::NetConnect) => out.push(O::CallB(crate::ir::B::NetConnect, 1)),
            P::Call(OpalBuiltin::NetClose) => out.push(O::CallB(crate::ir::B::NetClose, 1)),
            P::Call(OpalBuiltin::NetRecvLine) => out.push(O::CallB(crate::ir::B::NetRecvLine, 1)),
            P::Call(OpalBuiltin::NetTryRecv) => out.push(O::CallB(crate::ir::B::NetTryRecv, 1)),
            P::Call2(OpalBuiltin::NetSend) => out.push(O::CallB(crate::ir::B::NetSend, 2)),


            P::DictGet => out.push(O::DictGet),
            _ => return Err(alloc::format!("opal->ir: unsupported for JIT: {:?}", ins)),
        }
    }
    Ok(out)
}

pub fn compile_to_bytecode(src: &str) -> Result<(Vec<Instr>, u16), OpalError> {
    let (_p, code, n) = compile_module(src)?;
    Ok((code, n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    fn out(src: &str) -> Vec<String> { run(src, 5_000_000).unwrap().stdout }

    #[test] fn arithmetic_and_print() { assert_eq!(out("print(1 + 2 * 3) print((1 + 2) * 3)"), vec!["7".to_string(), "9".to_string()]); }
    #[test] fn variables_and_while() { assert_eq!(out("let s = 0\nlet i = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s)"), vec!["15".to_string()]); }
    #[test] fn strings_and_concat() { assert_eq!(out("let a = \"hel\"\nlet b = \"lo\"\nprint(a + b)\nprint(len(a + b))"), vec!["hello".to_string(), "5".to_string()]); }
    #[test] fn lists_index_and_mutation() { assert_eq!(out("let xs = [1, 2, 3]\nxs[0] = 10\nprint(xs[0])\nprint(xs)\nprint(len(xs))"), vec!["10".to_string(), "[10, 2, 3]".to_string(), "3".to_string()]); }
    #[test] fn list_alias() { assert_eq!(out("let a = [1, 2]\nlet b = a\nb[0] = 99\nprint(a[0])"), vec!["99".to_string()]); }
    #[test] fn dicts() { assert_eq!(out("let d = {\"x\": 1, \"y\": 2}\nd[\"x\"] = 10\nprint(d[\"x\"] + d[\"y\"])\nprint(len(d))"), vec!["12".to_string(), "2".to_string()]); }
    #[test] fn if_elif_else() { assert_eq!(out("let x = 0\nif x == 1 { print(1) } elif x == 0 { print(2) } else { print(3) }"), vec!["2".to_string()]); }
    #[test] fn factorial_list() { assert_eq!(out("let r = [1]\nlet n = 6\nwhile n > 1 { r[0] = r[0] * n\nn = n - 1 }\nprint(r[0])"), vec!["720".to_string()]); }

    #[test] fn user_function() {
        assert_eq!(out("fn add(a, b) { return a + b }\nprint(add(20, 22))"), vec!["42".to_string()]);
    }
    #[test] fn functions_recursive() {
        // fact(n) = n * fact(n-1) ; fact(0)=1
        let src = "fn fact(n) { if n <= 1 { return 1 }\nreturn n * fact(n - 1) }\nprint(fact(5))";
        assert_eq!(out(src), vec!["120".to_string()]);
    }

    #[test] fn async_spawn_await_basic() {
        // worker runs as a task; await it; main resumes after it completes.
        let src = "async fn worker() { print(1)\nprint(2) }\nlet h = spawn(worker())\nprint(0)\nawait h\nprint(3)";
        // prints 0, then worker prints 1,2, then 3 — but scheduling: main runs to await,
        // printing 0 first; spawn only schedules. So order: 0,1,2,3.
        assert_eq!(out(src), vec!["0".to_string(), "1".to_string(), "2".to_string(), "3".to_string()]);
    }

    #[test] fn async_two_tasks_interleave() {
        // two workers, each prints its id; await both.
        let src = "async fn a() { print(\"a\") }\nasync fn b() { print(\"b\") }\nlet ha = spawn(a())\nlet hb = spawn(b())\nawait ha\nawait hb\nprint(\"done\")";
        let o = out(src);
        assert_eq!(o.last(), Some(&"done".to_string()));
        assert!(o.contains(&"a".to_string()) && o.contains(&"b".to_string()));
    }

    struct MockHost { log: alloc::vec::Vec<String> }
    impl Host for MockHost {
        fn net_connect(&mut self, p: i64) -> i64 { self.log.push(alloc::format!("connect {}", p)); 7 }
        fn net_send(&mut self, f: i64, m: &str) -> i64 { self.log.push(alloc::format!("send {} {}", f, m)); m.len() as i64 }
        fn net_recv_line(&mut self, f: i64) -> String { self.log.push(alloc::format!("recv {}", f)); "OK".to_string() }
        fn net_close(&mut self, f: i64) -> i64 { self.log.push(alloc::format!("close {}", f)); 0 }
        fn net_try_recv_line(&mut self, _f: i64) -> Option<String> { Some("OK".to_string()) }
    }
    #[test] fn net_builtins() {
        let mut h = MockHost { log: alloc::vec::Vec::new() };
        let src = "let c = net_connect(19100)\nlet fd = unwrap(c)\nlet n = unwrap(net_send(fd, \"hi\"))\nlet r = unwrap(net_recv_line(fd))\nnet_close(fd)\nprint(r)";
        let o = run_with_host(src, 1_000_000, &mut h).unwrap();
        assert_eq!(o.stdout, vec!["OK".to_string()]);
    }
    #[test]
    fn list_encoding_roundtrip_on_heap() {
        // A list of mixed values encodes into Obj.data and decodes back identically.
        let mut nod = Nodule::new();
        let dom = nod.spawn("opal", GcPolicy::RefcountCycle);
        let sh = nod.str_new(dom, b"hi").unwrap();
        let items = alloc::vec![Val::Int(42), Val::Str(sh), Val::Bool(true), Val::Int(-7)];
        let data = encode_list(&items);
        let kids = container_children(&items);
        let h = nod.heap_alloc(dom, VTAG_LIST, kids).unwrap();
        nod.set_obj(dom, h, data, container_children(&items));
        let back = opal_list(&nod.domains[dom].heap, h);
        assert_eq!(back.len(), 4);
        assert!(back[0].eq(&Val::Int(42), &nod.domains[dom].heap));
        assert!(back[1].eq(&Val::Str(sh), &nod.domains[dom].heap));
        assert!(back[3].eq(&Val::Int(-7), &nod.domains[dom].heap));
    }

    #[test]
    fn heap_gc_reclaims_unrooted_lists() {
        // Rooted list survives a collection; after roots are dropped, sweep frees it.
        let mut nod = Nodule::new();
        let dom = nod.spawn("opal", GcPolicy::RefcountCycle);
        let items = alloc::vec![Val::Int(1), Val::Int(2)];
        let data = encode_list(&items);
        let h = nod.heap_alloc(dom, VTAG_LIST, Vec::new()).unwrap();
        nod.set_obj(dom, h, data, Vec::new());
        assert_eq!(opal_list(&nod.domains[dom].heap, h).len(), 2);
        nod.collect(dom, &[h]);
        assert_eq!(opal_list(&nod.domains[dom].heap, h).len(), 2, "rooted survives");
        let freed = nod.collect(dom, &[]);
        assert_eq!(freed, 1, "unrooted list swept by the shared GC");
    }

    #[test]
    fn heap_gc_traces_nested_containers() {
        // outer=[inner] : inner must be kept alive by the outer's traced children.
        let mut nod = Nodule::new();
        let dom = nod.spawn("opal", GcPolicy::MarkSweep);
        let inner_items = alloc::vec![Val::Int(7)];
        let inner = nod.heap_alloc(dom, VTAG_LIST, Vec::new()).unwrap();
        nod.set_obj(dom, inner, encode_list(&inner_items), Vec::new());
        let outer_items = alloc::vec![Val::List(inner)];
        let kids = container_children(&outer_items);
        let outer = nod.heap_alloc(dom, VTAG_LIST, kids.clone()).unwrap();
        nod.set_obj(dom, outer, encode_list(&outer_items), kids);
        // root only the outer; inner is reachable through it
        nod.collect(dom, &[outer]);
        assert_eq!(nod.live_count(dom), 2, "nested inner container traced from outer");
        assert_eq!(opal_list(&nod.domains[dom].heap, inner).len(), 1);
    }

    #[test]
    fn containers_live_on_nodule_domain_heap() {
        // Opal lists/dicts are allocated on the shared domain heap; after the run the
        // domain reports live managed objects (not a private Rc graph).
        let (nod, d) = run_on_nodule("let a = [1, 2, 3]\nlet b = {\"x\": 1}\nprint(len(a) + len(b))", 1_000_000).unwrap();
        assert_eq!(nod.output(d), vec!["4".to_string()]);
        assert!(nod.live_count(d) >= 2, "list + dict are heap objects on the domain heap");
    }

    #[test]
    fn cross_domain_send_recv() {
        // Two Opal domains on ONE Nodule: domain 0 sends a list to domain 1's mailbox
        // (a zero-copy reference via the interop protocol); domain 1 receives it and
        // reports length. The object keeps its identity on the owner's heap.
        let mut nod = Nodule::new();
        let d0 = nod.spawn("a", GcPolicy::RefcountCycle);
        let d1 = nod.spawn("b", GcPolicy::RefcountCycle);
        let _ = run_source_in_nodule("let xs = [10, 20, 30]\nsend(xs, 1)\nprint(len(xs))", 1_000_000, &mut nod, d0).unwrap();
        let out = run_source_in_nodule("let got = recv()\nprint(len(got))\nprint(got[1])", 1_000_000, &mut nod, d1).unwrap();
        assert_eq!(out.stdout, vec!["3".to_string(), "20".to_string()]);
        // the list is still owned by d0 (identity preserved); d1 has no isolated copy.
        assert!(nod.live_count(d0) >= 1);
    }

    #[test]
    fn opal_list_crosses_domain_zero_copy_via_caps() {
        // Consistency test for the Interop protocol: an Opal program sends a list to
        // another domain; a *reader* (host / other language) inspects the very same
        // object through the capability views, with no copy onto the reader's heap.
        use crate::caps::{as_seq, InteropVal};
        use crate::nodule::{Ref, V};
        let mut nod = Nodule::new();
        let d0 = nod.spawn("opal", GcPolicy::RefcountCycle);
        let d1 = nod.spawn("basalt-reader", GcPolicy::MarkSweep);
        // Opal builds [10, 20, 30] on d0 and sends it to domain 1.
        let _ = run_source_in_nodule("let xs = [10, 20, 30]\nsend(xs, 1)", 1_000_000, &mut nod, d0).unwrap();
        let before = nod.stats(d1).total_alloc;
        let got = match nod.recv(d1) { Some(V::Ref(r)) => r, other => panic!("expected zero-copy Ref, got {:?}", other) };
        assert_eq!(got.dom, d0, "reference keeps the owner domain");
        // Read the list in place via the `as_seq` capability — nothing materialized.
        let seq = as_seq(&nod, got).expect("as_seq");
        assert_eq!(seq, alloc::vec![InteropVal::Int(10), InteropVal::Int(20), InteropVal::Int(30)]);
        assert_eq!(nod.stats(d1).total_alloc, before, "no copy onto the reader's heap");
        assert_eq!(nod.live_count(d1), 0);
        // release the reference; the owner may now reclaim it
        nod.unpin(got);
        let _ = Ref { dom: d0, handle: got.handle };
    }

    #[test] fn container_methods() {
        // list/dict methods: append, pop, contains, keys, values
        let src = "let xs = [1,2,3]\nxs.append(4)\nprint(len(xs))\nprint(xs.pop())\nprint(len(xs))\nprint(xs.contains(2))\nlet d = {\"a\": 10, \"b\": 20}\nprint(len(d.keys()))\nprint(d.values())";
        // values() order follows insertion; check via sort-independent sum is overkill;
        // just assert structural facts.
        let o = out(src);
        assert_eq!(o[0], "4");      // len after append
        assert_eq!(o[1], "4");      // popped value
        assert_eq!(o[2], "3");      // len after pop
        assert_eq!(o[3], "True");   // contains(2)
        assert_eq!(o[4], "2");      // keys count
        assert!(o[5] == "[10, 20]" || o[5] == "[20, 10]");
    }

    #[test] fn for_loops() {
        assert_eq!(out("for i in range(3) { print(i) }"), vec!["0","1","2"]);
        assert_eq!(out("for j in range(1, 4) { print(j) }"), vec!["1","2","3"]);
        assert_eq!(out("let s = 0\nfor x in [10, 20, 30] { s = s + x }\nprint(s)"), vec!["60"]);
    }

    #[test] fn break_continue() {
        assert_eq!(out("let i = 0\nwhile i < 10 { if i == 3 { break }\nprint(i)\ni = i + 1 }"), vec!["0","1","2"]);
        assert_eq!(out("for j in range(6) { if j == 2 { continue }\nif j == 5 { break }\nprint(j) }"), vec!["0","1","3","4"]);
        assert_eq!(out("let s = 0\nfor x in [1,2,3,4,5] { if x == 3 { continue }\ns = s + x }\nprint(s)"), vec!["12"]);
    }

    #[test] fn boolean_ops() {
        assert_eq!(out("print(5 > 0 and 5 < 10)"), vec!["True"]);
        assert_eq!(out("print(5 == 0 or 5 == 5)"), vec!["True"]);
        assert_eq!(out("print(not (5 == 5))"), vec!["False"]);
        assert_eq!(out("if 1 < 2 and 2 < 3 { print(7) }"), vec!["7"]);
    }

    #[test] fn short_circuit_and_or() {
        // Python semantics: `and`/`or` return an operand and do NOT evaluate the right
        // side when short-circuited.
        // false and X -> X not evaluated (no print from side()).
        assert_eq!(out("fn side() { print(\"EVAL\") print(1) return 1 }\nif false and side() { }\nprint(\"done\")"), vec!["done"]);
        // true or X -> X not evaluated.
        assert_eq!(out("fn side() { print(\"EVAL\") print(1) return 1 }\nif true or side() { print(\"ok\") }"), vec!["ok"]);
        // right side IS evaluated when needed (true and X / false or X).
        assert_eq!(out("fn side() { print(\"EVAL\") return 1 }\nprint(true and side())"), vec!["EVAL","1"]);
        assert_eq!(out("fn side() { print(\"EVAL\") return 7 }\nprint(false or side())"), vec!["EVAL","7"]);
        // operand-valued results (not forced bools).
        assert_eq!(out("print(0 or 42)"), vec!["42"]);
        assert_eq!(out("print(7 and 9)"), vec!["9"]);
        assert_eq!(out("print(5 or 99)"), vec!["5"]);
        assert_eq!(out("print(0 and 99)"), vec!["0"]);
    }

    #[test] fn result_helpers() {
        // constructors + predicates
        assert_eq!(out("print(is_ok(ok(1)))\nprint(is_err(err(\"e\")))"), vec!["True","True"]);
        // unwrap_or: value on Ok, default on Err
        assert_eq!(out("print(unwrap_or(ok(42), 0))\nprint(unwrap_or(err(\"x\"), 99))"), vec!["42","99"]);
        // ok_val / err_val extraction (sentinel 0 when not present)
        assert_eq!(out("print(ok_val(ok(7)))\nprint(ok_val(err(1)))\nprint(err_val(err(\"bad\")))\nprint(err_val(ok(1)))"), vec!["7","0","bad","0"]);
        // map_ok / map_err
        assert_eq!(out("print(unwrap(map_ok(ok(42), 8)))"), vec!["50"]);
        assert_eq!(out("let e = map_err(err(5), 3)\nprint(is_err(e))\nprint(err_val(e))"), vec!["True","8"]);
        // map_ok leaves Err unchanged, map_err leaves Ok unchanged
        assert_eq!(out("print(is_err(map_ok(err(1), 9)))"), vec!["True"]);
        assert_eq!(out("print(is_ok(map_err(ok(1), 9)))"), vec!["True"]);
        // and_then: Ok chains to Ok(arg); Err propagates
        assert_eq!(out("print(unwrap(and_then(ok(1), 7)))"), vec!["7"]);
        assert_eq!(out("print(is_err(and_then(err(1), 7)))"), vec!["True"]);
    }

    #[test] fn format_specs() {
        assert_eq!(out("print(\"{:>5}\".format(42))"), vec!["   42"]);
        assert_eq!(out("print(\"{:<5}\".format(42))"), vec!["42   "]);
        assert_eq!(out("print(\"{:^5}\".format(42))"), vec![" 42  "]);
        assert_eq!(out("print(\"{:05d}\".format(42))"), vec!["00042"]);
        assert_eq!(out("print(\"[{:>8}]\".format(\"hi\"))"), vec!["[      hi]"]);
        assert_eq!(out("print(\"{:>4}|{:<4}\".format(1, 2))"), vec!["   1|2   "]);
        assert_eq!(out("print(\"{0:>3}-{1:>3}\".format(1, 22))"), vec!["  1- 22"]);
    }

    #[test] fn comments() {
        // '#' line comments: leading, trailing, and inside a class body.
        assert_eq!(out("# leading\nprint(42)   # trailing"), vec!["42"]);
        assert_eq!(out("let x = 5  # set\nprint(x)"), vec!["5"]);
        // comment lines inside a class method body must not become tokens
        let src = "class P {\nfn init(self, v) { # ctor\n# assign\nself.v = v\n}\nfn get(self) { return self.v } # read\n}\nlet p = P()\np.init(9)\nprint(p.get()) # 9";
        assert_eq!(out(src), vec!["9"]);
    }

    #[test] fn classes_multi_dispatch() {
        // two classes with same-named methods (init/get) must dispatch by the variable's type
        let src = "class A { fn init(self) { self.v = 1 }  fn get(self) { return self.v } }\nclass B { fn init(self) { self.v = 2 }  fn get(self) { return self.v } }\nlet a = A()\na.init()\nlet b = B()\nb.init()\nprint(a.get())\nprint(b.get())";
        assert_eq!(out(src), vec!["1","2"]);
    }

    #[test] fn classes() {
        // construction, field set in a method, method call, attribute read/write
        let src = "class Point {\nfn init(self, x, y) { self.x = x  self.y = y }\nfn sum(self) { return self.x + self.y }\n}\nlet p = Point()\np.init(3, 4)\nprint(p.sum())\nprint(p.x)\np.x = 100\nprint(p.sum())";
        assert_eq!(out(src), vec!["7","3","104"]);
        // mutable state through methods + second class with args
        let src2 = "class Counter {\nfn init(self) { self.n = 0 }\nfn inc(self, by) { self.n = self.n + by }\nfn get(self) { return self.n }\n}\nlet c = Counter()\nc.init()\nc.inc(5)\nc.inc(10)\nprint(c.get())";
        assert_eq!(out(src2), vec!["15"]);
        let src3 = "class Rect {\nfn set(self, w, h) { self.w = w  self.h = h }\nfn area(self) { return self.w * self.h }\n}\nlet r = Rect()\nr.set(6, 7)\nprint(r.area())";
        assert_eq!(out(src3), vec!["42"]);
    }

    #[test] fn method_on_literal_and_call() {
        // .len() on literals and call results (len is a keyword token -> method name)
        assert_eq!(out("print(\"abc\".len())"), vec!["3"]);
        assert_eq!(out("print([1,2,3].len())"), vec!["3"]);
        assert_eq!(out("print({\"a\":1}.len())"), vec!["1"]);
        // method chaining on a literal / call result
        assert_eq!(out("print(\"Hi\".lower())"), vec!["hi"]);
        assert_eq!(out("print(\"a,b,c\".split(\",\"))"), vec!["[\"a\", \"b\", \"c\"]"]);
        assert_eq!(out("fn mk() { return \"hello\" }\nprint(mk().len())\nprint(mk().upper())"), vec!["5","HELLO"]);
        assert_eq!(out("let xs = [3,1,2]\nprint(xs.copy().len())"), vec!["3"]);
        assert_eq!(out("print(\"a b c\".split(\" \").len())"), vec!["3"]);
    }

    #[test] fn seq_methods() {
        assert_eq!(out("let xs = [10,20,30,20,40]\nprint(xs.index(20))\nprint(xs.index(40))"), vec!["1","4"]);
        assert!(run("print([1,2].index(9))", 100000).is_err());   // not found -> error
        assert_eq!(out("let xs = [10,20,30,20,40]\nprint(xs.count(20))\nprint(xs.count(99))"), vec!["2","0"]);
        assert_eq!(out("print(reversed([1,2,3]))"), vec!["[3, 2, 1]"]);
        // works on tuples too
        assert_eq!(out("let t = (1,2,3)\nprint(t.index(2))\nprint(reversed(t))"), vec!["1","[3, 2, 1]"]);
    }

    #[test] fn tuples() {
        // construction, indexing, len
        assert_eq!(out("let t = (1, 2, 3)\nprint(t[0])\nprint(t[2])\nprint(len(t))"), vec!["1","3","3"]);
        // structural equality
        assert_eq!(out("print((1, 2, 3) == (1, 2, 3))"), vec!["True"]);
        assert_eq!(out("print((1, 2, 3) == (1, 2, 9))"), vec!["False"]);
        // distinct from list, has its own type/display
        assert_eq!(out("print((1,2) == [1,2])"), vec!["False"]);
        assert_eq!(out("print(type((1,2)))"), vec!["tuple"]);
        assert_eq!(out("print((1, 2, 3))"), vec!["(1, 2, 3)"]);
        // single-element tuple
        assert_eq!(out("print((5,)[0])"), vec!["5"]);
        // tuple unpacking
        assert_eq!(out("let a, b = (10, 20)\nprint(a + b)"), vec!["30"]);
    }

    #[test] fn sets() {
        // dedup + membership
        assert_eq!(out("let s = set([1,2,2,3,3,3])\nprint(len(s))\nprint(s.contains(2))\nprint(s.contains(9))"), vec!["3","True","False"]);
        // in-place add, duplicate ignored
        assert_eq!(out("let s = set([1])\ns.add(2)\ns.add(2)\nprint(len(s))"), vec!["2"]);
        // set algebra
        assert_eq!(out("let a = set([1,2,3])\nlet b = set([3,4,5])\nprint(len(a.union(b)))\nprint(len(a.intersection(b)))\nprint(len(a.difference(b)))"), vec!["5","1","2"]);
        // empty set + iteration
        assert_eq!(out("let e = set()\ne.add(7)\nprint(len(e))"), vec!["1"]);
        assert_eq!(out("for x in set([2,2,8]) { print(x) }"), vec!["2","8"]);
    }

    #[test] fn multiple_assignment() {
        // basic
        assert_eq!(out("a, b = 1, 2\nprint(a)\nprint(b)"), vec!["1","2"]);
        // swap (uses original values via temp)
        assert_eq!(out("let x = 10\nlet y = 20\nx, y = y, x\nprint(x)\nprint(y)"), vec!["20","10"]);
        // unpack a list variable
        assert_eq!(out("let p = [3, 4]\nlet c = 0\nlet d = 0\nc, d = p\nprint(c)\nprint(d)"), vec!["3","4"]);
        // let-unpack declaring new vars
        assert_eq!(out("let a, b = 100, 200\nprint(a + b)"), vec!["300"]);
        // three-way, and consistency with for k, v
        assert_eq!(out("let a, b, c = 1, 2, 3\nprint(a + b + c)"), vec!["6"]);
        assert_eq!(out("let d = {\"a\": 1}\nfor k, v in d.items() { print(k + str(v)) }"), vec!["a1"]);
    }

    #[test] fn str_format() {
        // .format
        assert_eq!(out("print(\"{} {}\".format(\"hello\", \"world\"))"), vec!["hello world"]);
        assert_eq!(out("print(\"{} + {} = {}\".format(2, 3, 5))"), vec!["2 + 3 = 5"]);
        assert_eq!(out("print(\"{1} before {0}\".format(\"B\", \"A\"))"), vec!["A before B"]);
        assert_eq!(out("print(\"escaped {{braces}} {}\".format(42))"), vec!["escaped {braces} 42"]);
        // %-style
        assert_eq!(out("print(\"%s is %d years\" % [\"Bob\", 30])"), vec!["Bob is 30 years"]);
        assert_eq!(out("print(\"%d%%\" % 50)"), vec!["50%"]);
        assert_eq!(out("print(\"plain %s\" % \"x\")"), vec!["plain x"]);
        assert_eq!(out("print(\"%s-%s\" % [\"a\", \"b\"])"), vec!["a-b"]);
        // integer modulo unaffected
        assert_eq!(out("print(17 % 5)"), vec!["2"]);
        assert_eq!(out("print(7 % 2)"), vec!["1"]);
    }

    #[test] fn dict_mutation_and_anyall() {
        assert_eq!(out("let d = {\"a\":1,\"b\":2}\nprint(d.pop(\"a\"))\nprint(len(d))"), vec!["1","1"]);
        assert_eq!(out("let d = {\"a\":1}\nprint(d.pop(\"zz\", 99))"), vec!["99"]);
        assert!(run("let d = {\"a\":1}\nprint(d.pop(\"zz\"))", 100000).is_err());   // missing key w/o default errors
        // setdefault returns existing, else inserts
        assert_eq!(out("let d = {}\nprint(d.setdefault(\"c\", 3))\nprint(d.setdefault(\"c\", 999))\nprint(len(d))"), vec!["3","3","1"]);
        // update overwrites + adds
        assert_eq!(out("let d = {\"b\":2}\nd.update({\"b\":20,\"x\":5})\nprint(d[\"b\"])\nprint(d[\"x\"])"), vec!["20","5"]);
        // any / all
        assert_eq!(out("print(any([0,0,1]))\nprint(any([0,0]))\nprint(all([1,2,3]))\nprint(all([1,0,3]))"), vec!["True","False","True","False"]);
    }

    #[test] fn type_copy_join_expect() {
        // type()
        assert_eq!(out("print(type(42))"), vec!["int"]);
        assert_eq!(out("print(type(\"hi\"))"), vec!["str"]);
        assert_eq!(out("print(type([1]))"), vec!["list"]);
        assert_eq!(out("print(type({\"a\":1}))"), vec!["dict"]);
        // copy() is a shallow independent copy
        assert_eq!(out("let xs = [1,2,3]\nlet ys = xs.copy()\nys.append(4)\nprint(len(xs))\nprint(len(ys))"), vec!["3","4"]);
        assert_eq!(out("let d = {\"k\": 1}\nlet d2 = d.copy()\nd2[\"k\"] = 99\nprint(d[\"k\"])\nprint(d2[\"k\"])"), vec!["1","99"]);
        // str.join(list)
        assert_eq!(out("print(\",\".join([\"a\",\"b\",\"c\"]))"), vec!["a,b,c"]);
        assert_eq!(out("print(\"-\".join([1,2,3]))"), vec!["1-2-3"]);
        // expect on an Err Result raises a runtime error carrying the message.
        assert!(run("let r = net_try_recv(999)\nprint(expect(r, \"boom\"))", 100000).is_err());
    }

    #[test] fn numeric_and_seq_builtins() {
        assert_eq!(out("print(sum([1, 2, 3, 4]))"), vec!["10"]);
        assert_eq!(out("print(sum([]))"), vec!["0"]);
        assert_eq!(out("print(min([5, 2, 8, 1]))"), vec!["1"]);
        assert_eq!(out("print(max([5, 2, 8, 1]))"), vec!["8"]);
        assert_eq!(out("print(min(3, 9))"), vec!["3"]);
        assert_eq!(out("print(max(3, 9))"), vec!["9"]);
        assert_eq!(out("print(min(9, 2, 7, 5))"), vec!["2"]);   // variadic
        assert_eq!(out("print(max(9, 2, 7, 5))"), vec!["9"]);
        assert_eq!(out("print(abs(-7))"), vec!["7"]);
        assert_eq!(out("print(abs(5))"), vec!["5"]);
        assert_eq!(out("print(sorted([3, 1, 2]))"), vec!["[1, 2, 3]"]);
        assert_eq!(out("print(sorted([-3, 0, -1, 2]))"), vec!["[-3, -1, 0, 2]"]);
        assert_eq!(out("let e = enumerate([\"a\", \"b\"])\nprint(len(e))\nprint(e[1])"), vec!["2","[1, \"b\"]"]);
        assert_eq!(out("let z = zip([1, 2, 3], [\"x\", \"y\"])\nprint(len(z))\nprint(z[0])"), vec!["2","[1, \"x\"]"]);
    }

    #[test] fn power_and_floor_div() {
        // power (right-associative, binds tighter than * )
        assert_eq!(out("print(2 ** 10)"), vec!["1024"]);
        assert_eq!(out("print(2 ** 3 ** 2)"), vec!["512"]);   // 2**(3**2)
        assert_eq!(out("print(2 * 3 ** 2)"), vec!["18"]);     // 2 * (3**2)
        assert_eq!(out("print(2 ** 0)"), vec!["1"]);
        // floor division rounds toward -inf (Python)
        assert_eq!(out("print(7 // 2)"), vec!["3"]);
        assert_eq!(out("print(-7 // 2)"), vec!["-4"]);
        assert_eq!(out("print(7 // -2)"), vec!["-4"]);
        assert_eq!(out("print(-7 // -2)"), vec!["3"]);
        // mixed precedence
        assert_eq!(out("print(2 + 3 * 4)"), vec!["14"]);
        assert_eq!(out("print(10 // 3 + 10 % 3)"), vec!["4"]);   // 3 + 1
    }

    #[test] fn generators() {
        // for over a generator
        assert_eq!(out("fn count(n) { let i = 0 while i < n { yield i i = i + 1 } }\nfor x in count(3) { print(x) }"), vec!["0","1","2"]);
        // generator computing values, summed
        assert_eq!(out("fn sq(n) { let i = 1 while i <= n { yield i * i i = i + 1 } }\nlet s = 0\nfor v in sq(4) { s = s + v }\nprint(s)"), vec!["30"]);
        // next() drives statefully (interleaved resume)
        assert_eq!(out("fn sq(n) { let i = 1 while i <= n { yield i * i i = i + 1 } }\nlet g = sq(2)\nprint(next(g))\nprint(next(g))"), vec!["1","4"]);
        // explicit yields + exhaustion -> 0
        assert_eq!(out("fn one() { yield 42 }\nlet g = one()\nprint(next(g))\nprint(next(g))"), vec!["42","0"]);
        // generator with a loop + condition
        assert_eq!(out("fn evens(n) { let i = 0 while i < n { if i % 2 == 0 { yield i } i = i + 1 } }\nfor e in evens(6) { print(e) }"), vec!["0","2","4"]);
    }

    #[test] fn slicing() {
        // list slices
        assert_eq!(out("let xs = [10,20,30,40,50]\nprint(xs[1:3])"), vec!["[20, 30]"]);
        assert_eq!(out("print([10,20,30,40,50][:2])"), vec!["[10, 20]"]);
        assert_eq!(out("print([10,20,30,40,50][3:])"), vec!["[40, 50]"]);
        assert_eq!(out("print([10,20,30,40,50][:])"), vec!["[10, 20, 30, 40, 50]"]);
        assert_eq!(out("print([10,20,30,40,50][-2:])"), vec!["[40, 50]"]);
        assert_eq!(out("print([10,20,30,40,50][:-1])"), vec!["[10, 20, 30, 40]"]);
        // string slices
        assert_eq!(out("print(\"hello world\"[0:5])"), vec!["hello"]);
        assert_eq!(out("print(\"hello world\"[6:])"), vec!["world"]);
        assert_eq!(out("print(\"hello world\"[-5:])"), vec!["world"]);
        // bounds clamping + inverted -> empty
        assert_eq!(out("print([1,2,3][5:10])"), vec!["[]"]);
        assert_eq!(out("print([1,2,3][2:1])"), vec!["[]"]);
        assert_eq!(out("print(len(\"abc\"[2:5]))"), vec!["1"]);
        // plain indexing still works
        assert_eq!(out("print([1,2,3][2])"), vec!["3"]);
    }

    #[test] fn dict_comprehensions() {
        // transform: {x: x*x}
        assert_eq!(out("let d = {x: x * x for x in [2, 3]}\nprint(d[2])\nprint(d[3])"), vec!["4","9"]);
        // filter
        assert_eq!(out("let d = {x: x for x in [1,2,3,4] if x % 2 == 0}\nprint(len(d))"), vec!["2"]);
        // f-string keys + range source
        assert_eq!(out("let d = {f\"k{i}\": i * 10 for i in range(3)}\nprint(d[\"k2\"])\nprint(d[\"k0\"])"), vec!["20","0"]);
        // empty source
        assert_eq!(out("let d = {x: x for x in []}\nprint(len(d))"), vec!["0"]);
        // values sum via items
        assert_eq!(out("let d = {x: x * 2 for x in range(4)}\nlet s = 0\nfor k, v in d.items() { s = s + v }\nprint(s)"), vec!["12"]);
        // plain dict literal still works alongside
        assert_eq!(out("let d = {\"a\": 1}\nprint(d[\"a\"])"), vec!["1"]);
    }

    #[test] fn list_comprehensions() {
        // transform
        assert_eq!(out("print([x * x for x in [1,2,3,4]])"), vec!["[1, 4, 9, 16]"]);
        // filter
        assert_eq!(out("print([x for x in [1,2,3,4,5] if x % 2 == 0])"), vec!["[2, 4]"]);
        // transform + filter
        assert_eq!(out("print([x * 10 for x in [1,2,3,4] if x > 2])"), vec!["[30, 40]"]);
        // range source + expression element (f-string)
        assert_eq!(out("print([f\"n={x}\" for x in range(3)])"), vec!["[\"n=0\", \"n=1\", \"n=2\"]"]);
        // nested comprehension
        assert_eq!(out("print([[y for y in range(2)] for x in range(2)])"), vec!["[[0, 1], [0, 1]]"]);
        // range() as a value
        assert_eq!(out("print(range(3))"), vec!["[0, 1, 2]"]);
    }

    #[test] fn print_multiple_args() {
        assert_eq!(out("print(\"a\", \"b\", 3)"), vec!["a b 3"]);
        assert_eq!(out("print(42)"), vec!["42"]);
        assert_eq!(out("print(\"x\", 1 + 2, \"y\")"), vec!["x 3 y"]);
        assert_eq!(out("print()"), vec![""]);
        assert_eq!(out("let a = \"q\"\nprint(a, a)"), vec!["q q"]);
    }

    #[test] fn dict_items_and_kv_for() {
        // dict.items() returns a list of [key,value] pairs.
        assert_eq!(out("let d = {\"a\": 1, \"b\": 2}\nprint(len(d.items()))"), vec!["2"]);
        // multi-target for: k, v visited per pair.
        assert_eq!(out("let d = {\"a\": 1, \"b\": 2}\nfor k, v in d.items() { print(k) print(v) }"),
            vec!["a","1","b","2"]);
        // sum of values via items
        assert_eq!(out("let d = {\"x\": 10, \"y\": 20}\nlet s = 0\nfor k, v in d.items() { s = s + v }\nprint(s)"), vec!["30"]);
        // single-var iteration over items yields the [k,v] pair list
        assert_eq!(out("let d = {\"k\": 9}\nfor pair in d.items() { print(pair[0]) print(pair[1]) }"), vec!["k","9"]);
    }

    #[test] fn string_methods() {
        assert_eq!(out("print(\"Hello\".upper())"), vec!["HELLO"]);
        assert_eq!(out("print(\"Hello\".lower())"), vec!["hello"]);
        assert_eq!(out("print(\"  x  \".strip())"), vec!["x"]);
        assert_eq!(out("print(\"Hello World\".find(\"World\"))"), vec!["6"]);
        assert_eq!(out("print(\"abc\".find(\"z\"))"), vec!["-1"]);
        assert_eq!(out("print(\"hello\".startswith(\"he\"))"), vec!["True"]);
        assert_eq!(out("print(\"hello\".endswith(\"lo\"))"), vec!["True"]);
        assert_eq!(out("let p = \"a b c\".split(\" \")\nprint(len(p))\nprint(p[2])"), vec!["3","c"]);
        assert_eq!(out("print(\"a-b-c\".replace(\"-\", \"+\"))"), vec!["a+b+c"]);
    }

    #[test] fn fstrings() {
        assert_eq!(out("let name = \"bob\"\nprint(f\"hello {name}!\")"), vec!["hello bob!"]);
        assert_eq!(out("let n = 42\nprint(f\"{n} {n * 2}\")"), vec!["42 84"]);
        assert_eq!(out("print(f\"{1 + 2} is three\")"), vec!["3 is three"]);
        assert_eq!(out("let x = 5\nprint(f\"{{literal}} {x}\")"), vec!["{literal} 5"]);
        assert_eq!(out("let d = {\"k\": 7}\nprint(f\"v={d[\"k\"]}\")"), vec!["v=7"]);
        // f-string with no holes is just the literal
        assert_eq!(out("print(f\"plain\")"), vec!["plain"]);
    }

    #[test] fn loop_else() {
        // Python semantics: loop-else runs on normal completion, skipped on break;
        // continue does NOT skip else.
        // while: normal exit -> else runs.
        assert_eq!(out("let i = 0\nwhile i < 3 { i = i + 1 } else { print(\"E\") }"), vec!["E"]);
        // while: break -> else skipped.
        assert_eq!(out("let j = 0\nwhile j < 10 { if j == 2 { break }\nj = j + 1 } else { print(\"NO\") }\nprint(j)"), vec!["2"]);
        // for-range: normal -> else.
        assert_eq!(out("for k in range(2) { print(k) } else { print(\"E\") }"), vec!["0","1","E"]);
        // for-range: break -> else skipped.
        assert_eq!(out("for k in range(9) { if k == 1 { break } } else { print(\"NO\") }\nprint(\"done\")"), vec!["done"]);
        // for-list: normal -> else.
        assert_eq!(out("for x in [1,2] { } else { print(\"E\") }"), vec!["E"]);
        // continue does not skip else.
        assert_eq!(out("for k in range(3) { if k == 1 { continue }\nprint(k) } else { print(\"E\") }"), vec!["0","2","E"]);
    }

    #[test] fn dict_get_with_default() {
        assert_eq!(out("let d = {\"a\": 1}\nprint(d.get(\"a\", 0))"), vec!["1"]);
        assert_eq!(out("let d = {\"a\": 1}\nprint(d.get(\"z\", 99))"), vec!["99"]);
        // 1-arg get (index) still works on dict and list
        assert_eq!(out("let d = {\"a\": 5}\nprint(d.get(\"a\"))"), vec!["5"]);
        assert_eq!(out("print([10,20].get(1))"), vec!["20"]);
    }

    #[test] fn string_repeat_and_dict_iter() {
        assert_eq!(out("print(\"ab\" * 3)"), vec!["ababab"]);
        assert_eq!(out("let ks = []\nfor k in {\"a\":1,\"b\":2}.keys() { ks.append(k) }\nprint(len(ks))"), vec!["2"]);
    }

    #[test] fn div_by_zero() { assert!(matches!(run("print(1 / 0)", 1000), Err(OpalError::Runtime(_)))); }
}
