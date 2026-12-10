//! Opal — the Python-like, bytecode-interpreted language of the easy family.
//!
//! Opal is a **stack-based bytecode VM**: source → bytecode → run. This is the
//! dynamic, interpreted tier. Unlike the compiled languages, values are dynamic
//! and reference-typed: strings, lists and dicts are heap values shared by
//! reference (assignment copies the reference, exactly like Python), while ints
//! are immediate.
//!
//! v0 value model (`Val`):
//!   Int(i64) · Bool · Str(String) · List(Vec<Val>) · Dict(Vec<(Val,Val)>)
//! Reference semantics via `Rc<RefCell<..>>` for List/Dict so `b = a` aliases.
//! GC: reference-counted (Rc), deterministic drop — no tracing collector.
//!
//! Syntax (brace blocks for a simple lexer; Python-like semantics):
//! ```opal
//! let xs = [1, 2, 3]
//! xs[0] = 10
//! let d = {"a": 1, "b": 2}
//! d["c"] = 3
//! let s = "hi"
//! print(len(xs))      # builtins: len, and print of any value
//! print(xs[0] + len(d))
//! ```
//! Builtins: `len(x)` (string/list/dict), `print(x)`, `str(x)`, `int(x)`.
//! Operators: + - * / % on ints (and `+` concatenates strings/lists), comparisons,
//! `==`/`!=` deep-compare lists/dicts/strings. Indexing `a[i]`, `a[i] = v`.
//! Control: `if/elif/else`, `while`. Blocks use braces.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

// ---------------- dynamic values ----------------
#[derive(Clone)]
pub enum Val {
    Int(i64),
    Bool(bool),
    Str(String),
    List(Rc<RefCell<Vec<Val>>>),
    Dict(Rc<RefCell<Vec<(Val, Val)>>>),
}

impl core::fmt::Debug for Val {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Val::Int(v) => write!(f, "{}", v),
            Val::Bool(b) => write!(f, "{}", b),
            Val::Str(s) => write!(f, "{:?}", s),
            Val::List(l) => write!(f, "{:?}", l.borrow()),
            Val::Dict(d) => write!(f, "{:?}", d.borrow()),
        }
    }
}

impl Val {
    /// Truthiness (Python-ish: 0/""/[]/{} are false).
    fn truthy(&self) -> bool {
        match self {
            Val::Int(v) => *v != 0,
            Val::Bool(b) => *b,
            Val::Str(s) => !s.is_empty(),
            Val::List(l) => !l.borrow().is_empty(),
            Val::Dict(d) => !d.borrow().is_empty(),
        }
    }
    /// Value equality (deep for containers).
    fn eq(&self, other: &Val) -> bool {
        match (self, other) {
            (Val::Int(a), Val::Int(b)) => a == b,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Int(a), Val::Bool(b)) | (Val::Bool(b), Val::Int(a)) => (*a != 0) == *b,
            (Val::Str(a), Val::Str(b)) => a == b,
            (Val::List(a), Val::List(b)) => {
                if Rc::ptr_eq(a, b) { return true; }
                let (a, b) = (a.borrow(), b.borrow());
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.eq(y))
            }
            (Val::Dict(a), Val::Dict(b)) => {
                if Rc::ptr_eq(a, b) { return true; }
                let (a, b) = (a.borrow(), b.borrow());
                a.len() == b.len() && a.iter().all(|(k, v)| b.iter().any(|(k2, v2)| k.eq(k2) && v.eq(v2)))
            }
            _ => false,
        }
    }
    /// Display form for `print` (strings unquoted, lists/dicts Python-like).
    pub fn display(&self) -> String {
        match self {
            Val::Int(v) => format!("{}", v),
            Val::Bool(b) => (if *b { "True" } else { "False" }).to_string(),
            Val::Str(s) => s.clone(),
            Val::List(l) => {
                let items: Vec<String> = l.borrow().iter().map(|v| v.repr()).collect();
                format!("[{}]", items.join(", "))
            }
            Val::Dict(d) => {
                let items: Vec<String> = d.borrow().iter().map(|(k, v)| format!("{}: {}", k.repr(), v.repr())).collect();
                format!("{{{}}}", items.join(", "))
            }
        }
    }
    /// Repr form (strings quoted) used inside containers.
    fn repr(&self) -> String {
        match self {
            Val::Str(s) => format!("\"{}\"", s),
            other => other.display(),
        }
    }
    fn type_name(&self) -> &'static str {
        match self {
            Val::Int(_) => "int", Val::Bool(_) => "bool", Val::Str(_) => "str",
            Val::List(_) => "list", Val::Dict(_) => "dict",
        }
    }
}

// ---------------- bytecode ----------------
#[derive(Clone, Debug)]
pub enum Instr {
    PushInt(i64),
    PushBool(bool),
    PushStr(String),
    /// build a list from the top N stack values
    List(usize),
    /// build a dict from the top N (key,val) pairs (pushed k1,v1,k2,v2,...)
    Dict(usize),
    Load(u16),
    Store(u16),
    /// a[i] : push element `i` of the container on the stack top
    IndexGet,
    /// container[i] = v : stack is [container, i, v] -> stores, leaves v
    IndexSet,
    Add, Sub, Mul, Div, Rem,
    Eq, Ne, Lt, Gt, Le, Ge,
    Neg, Not,
    Jmp(u32),
    Jz(u32),
    Call(OpalBuiltin),
    Call2(OpalBuiltin),
    Pop,
    Print,
    Halt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpalBuiltin { Len, Str, Int, NetConnect, NetSend, NetRecvLine, NetClose }

/// Host services an embedding provides to Opal scripts (its "stdlib host"): an
/// interpreted language reaches the OS through its host, like CPython's C `socket`
/// module. Tests/CLI supply a real TCP implementation; other embeddings could too.
pub trait Host {
    fn net_connect(&mut self, port: i64) -> i64;
    fn net_send(&mut self, fd: i64, msg: &str) -> i64;
    fn net_recv_line(&mut self, fd: i64) -> String;
    fn net_close(&mut self, fd: i64) -> i64;
}
/// A host that refuses networking (default for pure scripts).
pub struct NoHost;
impl Host for NoHost {
    fn net_connect(&mut self, _p: i64) -> i64 { -1 }
    fn net_send(&mut self, _f: i64, _m: &str) -> i64 { -1 }
    fn net_recv_line(&mut self, _f: i64) -> String { String::new() }
    fn net_close(&mut self, _f: i64) -> i64 { -1 }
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
    Ident(String),
    Let, If, Else, Elif, While, Print, True, False, Len,
    Plus, Minus, Star, Slash, Percent,
    EqEq, Ne, Lt, Gt, Le, Ge, Assign,
    LParen, RParen, LBrace, RBrace,
    LBracket, RBracket,
    Comma, Colon,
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
            b'-' => { out.push(Tok::Minus); i += 1; }
            b'=' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::EqEq); i += 2; }
            b'=' => { out.push(Tok::Assign); i += 1; }
            b'!' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ne); i += 2; }
            b'<' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Le); i += 2; }
            b'>' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ge); i += 2; }
            b'<' => { out.push(Tok::Lt); i += 1; }
            b'>' => { out.push(Tok::Gt); i += 1; }
            b'"' | b'\'' => {
                let quote = c;
                i += 1;
                let s = i;
                while i < b.len() && b[i] != quote {
                    if b[i] == b'\\' && i + 1 < b.len() { i += 1; }
                    i += 1;
                }
                let raw = core::str::from_utf8(&b[s..i]).unwrap_or("");
                out.push(Tok::Str(unescape(raw)));
                i += 1; // closing quote
            }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                let v: i64 = core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| OpalError::Lex("bad int".into()))?;
                out.push(Tok::Int(v));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "let" => Tok::Let, "if" => Tok::If, "else" => Tok::Else, "elif" => Tok::Elif,
                    "while" => Tok::While, "print" => Tok::Print, "len" => Tok::Len,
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
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'), Some('t') => out.push('\t'),
                Some('r') => out.push('\r'), Some('\\') => out.push('\\'),
                Some('"') => out.push('"'), Some('\'') => out.push('\''),
                Some(other) => out.push(other), None => {}
            }
        } else { out.push(c); }
    }
    out
}

// ---------------- compiler ----------------
struct Compiler { code: Vec<Instr>, slots: BTreeMap<String, u16>, next_slot: u16 }
impl Compiler {
    fn slot(&mut self, name: &str) -> u16 {
        if let Some(s) = self.slots.get(name) { return *s; }
        let s = self.next_slot; self.next_slot += 1; self.slots.insert(name.to_string(), s); s
    }
    fn emit(&mut self, ins: Instr) -> usize { self.code.push(ins); self.code.len() - 1 }
}

struct Parser { t: Vec<Tok>, i: usize }
impl Parser {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn peek2(&self) -> Option<&Tok> { self.t.get(self.i + 1) }
    fn bump(&mut self) -> Option<Tok> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat(&mut self, w: &Tok) -> Result<(), OpalError> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) }
        else { Err(OpalError::Parse(format!("expected {:?}, got {:?}", w, self.peek()))) }
    }
}

fn compile(src: &str) -> Result<(Vec<Instr>, u16), OpalError> {
    let toks = lex(src)?;
    let mut p = Parser { t: toks, i: 0 };
    let mut c = Compiler { code: Vec::new(), slots: BTreeMap::new(), next_slot: 0 };
    let mut n = 0;
    while p.peek().is_some() { stmt(&mut p, &mut c)?; n += 1; }
    if n == 0 { return Err(OpalError::Parse("empty program".into())); }
    c.code.push(Instr::PushInt(0));
    c.code.push(Instr::Halt);
    Ok((c.code, c.next_slot))
}

fn stmt(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    match p.peek().cloned() {
        Some(Tok::Let) => {
            p.i += 1;
            let name = match p.bump() { Some(Tok::Ident(s)) => s, o => return Err(OpalError::Parse(format!("let: expected name, got {:?}", o))) };
            p.eat(&Tok::Assign)?;
            expr(p, c)?;
            let s = c.slot(&name);
            c.emit(Instr::Store(s));
            Ok(())
        }
        Some(Tok::Print) => {
            p.i += 1; p.eat(&Tok::LParen)?; expr(p, c)?; p.eat(&Tok::RParen)?;
            c.emit(Instr::Print);
            Ok(())
        }
        Some(Tok::If) => {
            p.i += 1;
            let end = compile_if(p, c)?;
            patch_all(c, &end);
            Ok(())
        }
        Some(Tok::While) => {
            p.i += 1;
            let head = c.code.len() as u32;
            expr(p, c)?;
            let jz = c.emit(Instr::Jz(0));
            p.eat(&Tok::LBrace)?;
            while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
            p.eat(&Tok::RBrace)?;
            c.emit(Instr::Jmp(head));
            let end = c.code.len() as u32;
            if let Instr::Jz(t) = &mut c.code[jz] { *t = end; }
            Ok(())
        }
        Some(Tok::Ident(name)) => {
            // A bare call statement like `net_close(fd)` or `print(x)`: if the next
            // token is '(' (and not an index assignment), parse as an expression stmt.
            if matches!(p.peek2(), Some(Tok::LParen)) {
                expr(p, c)?;
                c.emit(Instr::Pop);   // discard the result
                return Ok(());
            }
            // assignment target: either `x = e`, `x[i] = e`, or `x[i]` alone won't happen
            p.i += 1;
            if let Some(Tok::LBracket) = p.peek() {
                // index assignment: x[i] = e  -> push x, push i, push e, IndexSet
                let s = c.slot(&name);
                c.emit(Instr::Load(s));
                p.eat(&Tok::LBracket)?;
                expr(p, c)?;
                p.eat(&Tok::RBracket)?;
                p.eat(&Tok::Assign)?;
                expr(p, c)?;
                c.emit(Instr::IndexSet);
                // IndexSet mutates the container in place (reference) and leaves v on
                // the stack; discard it. The local still aliases the mutated object.
                c.emit(Instr::Pop);
                Ok(())
            } else {
                p.eat(&Tok::Assign)?;
                expr(p, c)?;
                let s = c.slot(&name);
                c.emit(Instr::Store(s));
                Ok(())
            }
        }
        o => Err(OpalError::Parse(format!("unexpected statement start {:?}", o))),
    }
}

fn compile_if(p: &mut Parser, c: &mut Compiler) -> Result<Vec<usize>, OpalError> {
    expr(p, c)?;
    let jz = c.emit(Instr::Jz(0));
    p.eat(&Tok::LBrace)?;
    while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
    p.eat(&Tok::RBrace)?;
    let mut end_jmps: Vec<usize> = Vec::new();
    match p.peek().cloned() {
        Some(Tok::Elif) => {
            end_jmps.push(c.emit(Instr::Jmp(0)));
            let t = c.code.len() as u32; if let Instr::Jz(x) = &mut c.code[jz] { *x = t; }
            p.i += 1;
            let mut more = compile_if(p, c)?; end_jmps.append(&mut more);
        }
        Some(Tok::Else) => {
            end_jmps.push(c.emit(Instr::Jmp(0)));
            let t = c.code.len() as u32; if let Instr::Jz(x) = &mut c.code[jz] { *x = t; }
            p.i += 1;
            p.eat(&Tok::LBrace)?;
            while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
            p.eat(&Tok::RBrace)?;
        }
        _ => { let t = c.code.len() as u32; if let Instr::Jz(x) = &mut c.code[jz] { *x = t; } }
    }
    Ok(end_jmps)
}

fn patch_all(c: &mut Compiler, jmps: &[usize]) {
    let end = c.code.len() as u32;
    for &j in jmps { if let Instr::Jmp(t) = &mut c.code[j] { *t = end; } }
}

fn expr(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> { cmp(p, c) }

fn cmp(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    add(p, c)?;
    let op = match p.peek() {
        Some(Tok::EqEq) => Some(Instr::Eq), Some(Tok::Ne) => Some(Instr::Ne),
        Some(Tok::Lt) => Some(Instr::Lt), Some(Tok::Gt) => Some(Instr::Gt),
        Some(Tok::Le) => Some(Instr::Le), Some(Tok::Ge) => Some(Instr::Ge),
        _ => None,
    };
    if let Some(ins) = op { p.i += 1; add(p, c)?; c.emit(ins); }
    Ok(())
}

fn add(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    mul(p, c)?;
    loop {
        let ins = match p.peek() { Some(Tok::Plus) => Instr::Add, Some(Tok::Minus) => Instr::Sub, _ => break };
        p.i += 1; mul(p, c)?; c.emit(ins);
    }
    Ok(())
}

fn mul(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    unary(p, c)?;
    loop {
        let ins = match p.peek() { Some(Tok::Star) => Instr::Mul, Some(Tok::Slash) => Instr::Div, Some(Tok::Percent) => Instr::Rem, _ => break };
        p.i += 1; unary(p, c)?; c.emit(ins);
    }
    Ok(())
}

fn unary(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    if let Some(Tok::Minus) = p.peek() { p.i += 1; unary(p, c)?; c.emit(Instr::Neg); return Ok(()); }
    atom(p, c)
}

fn atom(p: &mut Parser, c: &mut Compiler) -> Result<(), OpalError> {
    match p.bump() {
        Some(Tok::Int(v)) => { c.emit(Instr::PushInt(v)); Ok(()) }
        Some(Tok::Str(s)) => { c.emit(Instr::PushStr(s)); Ok(()) }
        Some(Tok::True) => { c.emit(Instr::PushBool(true)); Ok(()) }
        Some(Tok::False) => { c.emit(Instr::PushBool(false)); Ok(()) }
        Some(Tok::LParen) => { expr(p, c)?; p.eat(&Tok::RParen)?; Ok(()) }
        Some(Tok::LBracket) => {
            // list literal [e, e, ...]
            let mut n = 0;
            if p.peek() != Some(&Tok::RBracket) {
                loop {
                    expr(p, c)?; n += 1;
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; if p.peek() == Some(&Tok::RBracket) { break; } }
                    else { break; }
                }
            }
            p.eat(&Tok::RBracket)?;
            c.emit(Instr::List(n));
            Ok(())
        }
        Some(Tok::LBrace) => {
            // dict literal {k: v, ...}
            let mut n = 0;
            if p.peek() != Some(&Tok::RBrace) {
                loop {
                    expr(p, c)?; p.eat(&Tok::Colon)?; expr(p, c)?; n += 1;
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; if p.peek() == Some(&Tok::RBrace) { break; } }
                    else { break; }
                }
            }
            p.eat(&Tok::RBrace)?;
            c.emit(Instr::Dict(n));
            Ok(())
        }
        Some(Tok::Len) => {
            p.eat(&Tok::LParen)?; expr(p, c)?; p.eat(&Tok::RParen)?;
            c.emit(Instr::Call(OpalBuiltin::Len)); Ok(())
        }
        Some(Tok::Print) => { // print(x) used as a value -> treat as builtin returning unit(int 0)
            p.eat(&Tok::LParen)?; expr(p, c)?; p.eat(&Tok::RParen)?;
            c.emit(Instr::Print); c.emit(Instr::PushInt(0)); Ok(())
        }
        Some(Tok::Ident(name)) => {
            // 1-arg builtins: str(x) / int(x)
            if matches!(name.as_str(), "str" | "int") && p.peek() == Some(&Tok::LParen) {
                p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?;
                c.emit(Instr::Call(if name == "str" { OpalBuiltin::Str } else { OpalBuiltin::Int }));
                return Ok(());
            }
            // host net builtins
            if p.peek() == Some(&Tok::LParen) {
                match name.as_str() {
                    "net_connect" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetConnect)); return Ok(()); }
                    "net_close" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetClose)); return Ok(()); }
                    "net_send" => { p.i += 1; expr(p, c)?; p.eat(&Tok::Comma)?; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call2(OpalBuiltin::NetSend)); return Ok(()); }
                    "net_recv_line" => { p.i += 1; expr(p, c)?; p.eat(&Tok::RParen)?; c.emit(Instr::Call(OpalBuiltin::NetRecvLine)); return Ok(()); }
                    _ => {}
                }
            }
            let s = c.slot(&name);
            c.emit(Instr::Load(s));
            // index get chain: name[...] 
            if let Some(Tok::LBracket) = p.peek() {
                p.i += 1; expr(p, c)?; p.eat(&Tok::RBracket)?;
                c.emit(Instr::IndexGet);
            }
            Ok(())
        }
        o => Err(OpalError::Parse(format!("expected expression, got {:?}", o))),
    }
}

// ---------------- VM ----------------
pub struct RunOutput { pub exit: i64, pub stdout: Vec<String> }

pub struct Vm<'h> {
    stack: Vec<Val>,
    slots: Vec<Val>,
    out: Vec<String>,
    host: &'h mut dyn Host,
}

impl<'h> Vm<'h> {
    pub fn new(nslots: u16, host: &'h mut dyn Host) -> Self {
        Vm { stack: Vec::new(), slots: alloc::vec![Val::Int(0); nslots as usize], out: Vec::new(), host }
    }

    pub fn run(mut self, code: &[Instr], max_steps: u64) -> Result<RunOutput, OpalError> {
        let mut pc = 0usize;
        let mut steps = 0u64;
        loop {
            steps += 1;
            if steps > max_steps { return Err(OpalError::Runtime("step limit exceeded".into())); }
            let ins = code.get(pc).ok_or_else(|| OpalError::Runtime("pc out of range".into()))?;
            pc += 1;
            match ins {
                Instr::PushInt(v) => self.stack.push(Val::Int(*v)),
                Instr::PushBool(b) => self.stack.push(Val::Bool(*b)),
                Instr::PushStr(s) => self.stack.push(Val::Str(s.clone())),
                Instr::List(n) => {
                    let mut items = Vec::with_capacity(*n);
                    for _ in 0..*n { items.push(self.pop()?); }
                    items.reverse();
                    self.stack.push(Val::List(Rc::new(RefCell::new(items))));
                }
                Instr::Dict(n) => {
                    let mut pairs = Vec::with_capacity(*n);
                    for _ in 0..*n { let v = self.pop()?; let k = self.pop()?; pairs.push((k, v)); }
                    pairs.reverse();
                    self.stack.push(Val::Dict(Rc::new(RefCell::new(pairs))));
                }
                Instr::Load(s) => self.stack.push(self.slots.get(*s as usize).cloned().unwrap_or(Val::Int(0))),
                Instr::Store(s) => { let v = self.pop()?; if (*s as usize) < self.slots.len() { self.slots[*s as usize] = v; } }
                Instr::IndexGet => {
                    let idx = self.pop()?;
                    let cont = self.pop()?;
                    self.stack.push(index_get(&cont, &idx)?);
                }
                Instr::IndexSet => {
                    let v = self.pop()?;
                    let idx = self.pop()?;
                    let cont = self.pop()?;
                    index_set(&cont, &idx, v.clone())?;
                    self.stack.push(v);
                }
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Rem
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    self.stack.push(arith(ins, a, b)?);
                }
                Instr::Neg => {
                    let a = self.pop()?;
                    match a { Val::Int(v) => self.stack.push(Val::Int(-v)), Val::Bool(b) => self.stack.push(Val::Int(-(b as i64))), _ => return Err(OpalError::Runtime("unary - on non-number".into())) }
                }
                Instr::Not => { let a = self.pop()?; self.stack.push(Val::Bool(!a.truthy())); }
                Instr::Jmp(t) => pc = *t as usize,
                Instr::Jz(t) => { let c = self.pop()?; if !c.truthy() { pc = *t as usize; } }
                Instr::Call2(b) => {
                    let arg2 = self.pop()?;
                    let arg1 = self.pop()?;
                    let r = match b {
                        OpalBuiltin::NetSend => {
                            let fd = match arg1 { Val::Int(v) => v, _ => -1 };
                            let msg = arg2.display();
                            Val::Int(self.host.net_send(fd, &msg))
                        }
                        _ => unreachable!("Call2 only net_send"),
                    };
                    self.stack.push(r);
                }
                Instr::Call(b) => {
                    let a = self.pop()?;
                    let r = match b {
                        OpalBuiltin::Len => match &a {
                            Val::Str(s) => Val::Int(s.chars().count() as i64),
                            Val::List(l) => Val::Int(l.borrow().len() as i64),
                            Val::Dict(d) => Val::Int(d.borrow().len() as i64),
                            _ => return Err(OpalError::Runtime(format!("len() of {}", a.type_name()))),
                        },
                        OpalBuiltin::Str => Val::Str(a.display()),
                        OpalBuiltin::NetConnect => {
                            let port = match a { Val::Int(v) => v, _ => 0 };
                            Val::Int(self.host.net_connect(port))
                        }
                        OpalBuiltin::NetClose => {
                            let fd = match a { Val::Int(v) => v, _ => -1 };
                            Val::Int(self.host.net_close(fd))
                        }
                        OpalBuiltin::Int => match &a {
                            Val::Int(v) => Val::Int(*v),
                            Val::Bool(b) => Val::Int(*b as i64),
                            Val::Str(s) => Val::Int(s.trim().parse().map_err(|_| OpalError::Runtime("int() of non-numeric string".into()))?),
                            _ => return Err(OpalError::Runtime(format!("int() of {}", a.type_name()))),
                        },
                        OpalBuiltin::NetRecvLine => {
                            let fd = match a { Val::Int(v) => v, _ => -1 };
                            Val::Str(self.host.net_recv_line(fd))
                        }
                        OpalBuiltin::NetSend => unreachable!("Call2"),
                    };
                    self.stack.push(r);
                }
                Instr::Pop => { let _ = self.pop()?; }
                Instr::Print => { let v = self.pop()?; self.out.push(v.display()); }
                Instr::Halt => {
                    let exit = match self.stack.pop() { Some(Val::Int(v)) => v, Some(Val::Bool(b)) => b as i64, _ => 0 };
                    return Ok(RunOutput { exit, stdout: self.out });
                }
            }
        }
    }
    fn pop(&mut self) -> Result<Val, OpalError> { self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into())) }
}

fn index_get(cont: &Val, idx: &Val) -> Result<Val, OpalError> {
    match (cont, idx) {
        (Val::List(l), Val::Int(i)) => {
            let l = l.borrow();
            let n = l.len() as i64;
            let k = if *i < 0 { *i + n } else { *i };
            if k < 0 || k >= n { return Err(OpalError::Runtime(format!("list index {} out of range (len {})", i, n))); }
            Ok(l[k as usize].clone())
        }
        (Val::Dict(d), k) => {
            let d = d.borrow();
            match d.iter().find(|(kk, _)| kk.eq(k)) { Some((_, v)) => Ok(v.clone()), None => Err(OpalError::Runtime(format!("key {} not found", k.repr()))) }
        }
        (Val::Str(s), Val::Int(i)) => {
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len() as i64;
            let k = if *i < 0 { *i + n } else { *i };
            if k < 0 || k >= n { return Err(OpalError::Runtime("string index out of range".into())); }
            Ok(Val::Str(chars[k as usize].to_string()))
        }
        _ => Err(OpalError::Runtime(format!("cannot index {} with {}", cont.type_name(), idx.type_name()))),
    }
}

fn index_set(cont: &Val, idx: &Val, v: Val) -> Result<(), OpalError> {
    match (cont, idx) {
        (Val::List(l), Val::Int(i)) => {
            let mut l = l.borrow_mut();
            let n = l.len() as i64;
            let k = if *i < 0 { *i + n } else { *i };
            if k < 0 || k >= n { return Err(OpalError::Runtime("list index out of range".into())); }
            l[k as usize] = v; Ok(())
        }
        (Val::Dict(d), k) => {
            let mut d = d.borrow_mut();
            if let Some((_, vv)) = d.iter_mut().find(|(kk, _)| kk.eq(k)) { *vv = v; }
            else { d.push((k.clone(), v)); }
            Ok(())
        }
        _ => Err(OpalError::Runtime(format!("cannot index-assign {} with {}", cont.type_name(), idx.type_name()))),
    }
}

fn arith(ins: &Instr, a: Val, b: Val) -> Result<Val, OpalError> {
    use Instr::*;
    // equality/comparison first (work on any values)
    match ins {
        Eq => return Ok(Val::Bool(a.eq(&b))),
        Ne => return Ok(Val::Bool(!a.eq(&b))),
        _ => {}
    }
    // string/list concatenation for Add
    if let Add = ins {
        match (&a, &b) {
            (Val::Str(x), Val::Str(y)) => return Ok(Val::Str(format!("{}{}", x, y))),
            (Val::List(x), Val::List(y)) => { let mut v = x.borrow().clone(); v.extend(y.borrow().iter().cloned()); return Ok(Val::List(Rc::new(RefCell::new(v)))); }
            (Val::Str(x), other) => return Ok(Val::Str(format!("{}{}", x, other.display()))),
            _ => {}
        }
    }
    // numeric path
    let to_i = |v: &Val| -> Result<i64, OpalError> {
        match v { Val::Int(i) => Ok(*i), Val::Bool(b) => Ok(*b as i64), _ => Err(OpalError::Runtime(format!("expected number, got {}", v.type_name()))) }
    };
    let (x, y) = (to_i(&a)?, to_i(&b)?);
    Ok(match ins {
        Add => Val::Int(x.wrapping_add(y)), Sub => Val::Int(x.wrapping_sub(y)), Mul => Val::Int(x.wrapping_mul(y)),
        Div => { if y == 0 { return Err(OpalError::Runtime("division by zero".into())); } Val::Int(x / y) }
        Rem => { if y == 0 { return Err(OpalError::Runtime("division by zero".into())); } Val::Int(x % y) }
        Lt => Val::Bool(x < y), Gt => Val::Bool(x > y), Le => Val::Bool(x <= y), Ge => Val::Bool(x >= y),
        _ => return Err(OpalError::Runtime("unsupported op".into())),
    })
}

pub fn run(src: &str, max_steps: u64) -> Result<RunOutput, OpalError> {
    let mut host = NoHost;
    run_with_host(src, max_steps, &mut host)
}

pub fn run_with_host(src: &str, max_steps: u64, host: &mut dyn Host) -> Result<RunOutput, OpalError> {
    let (code, n) = compile(src)?;
    Vm::new(n, host).run(&code, max_steps)
}

pub fn compile_to_bytecode(src: &str) -> Result<(Vec<Instr>, u16), OpalError> { compile(src) }

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn out(src: &str) -> Vec<String> { run(src, 1_000_000).unwrap().stdout }

    #[test]
    fn arithmetic_and_print() {
        assert_eq!(out("print(1 + 2 * 3) print((1 + 2) * 3)"), vec!["7".to_string(), "9".to_string()]);
    }

    #[test]
    fn variables_and_while() {
        assert_eq!(out("let s = 0 let i = 1 while i <= 5 { s = s + i i = i + 1 } print(s)"), vec!["15".to_string()]);
    }

    #[test]
    fn strings_and_concat() {
        assert_eq!(out("let a = \"hel\" let b = \"lo\" print(a + b) print(len(a + b))"), vec!["hello".to_string(), "5".to_string()]);
    }

    #[test]
    fn lists_index_and_mutation() {
        assert_eq!(out("let xs = [1, 2, 3] xs[0] = 10 print(xs[0]) print(xs) print(len(xs))"),
                   vec!["10".to_string(), "[10, 2, 3]".to_string(), "3".to_string()]);
    }

    #[test]
    fn list_reference_semantics() {
        // a and b alias the same list (like Python)
        assert_eq!(out("let a = [1, 2] let b = a b[0] = 99 print(a[0])"), vec!["99".to_string()]);
    }

    #[test]
    fn dicts() {
        assert_eq!(out("let d = {\"x\": 1, \"y\": 2} d[\"x\"] = 10 print(d[\"x\"] + d[\"y\"]) print(len(d))"),
                   vec!["12".to_string(), "2".to_string()]);
    }

    #[test]
    fn string_index_and_int_str_builtins() {
        assert_eq!(out("let s = \"abc\" print(s[1]) print(int(\"42\") + 1) print(str(7) + \"!\")"),
                   vec!["b".to_string(), "43".to_string(), "7!".to_string()]);
    }

    #[test]
    fn if_elif_else() {
        assert_eq!(out("let x = 0 if x == 1 { print(1) } elif x == 0 { print(2) } else { print(3) }"), vec!["2".to_string()]);
    }

    #[test]
    fn factorial_with_list_accumulator() {
        // compute 6! with a loop; store into a list
        assert_eq!(out("let r = [1] let n = 6 while n > 1 { r[0] = r[0] * n n = n - 1 } print(r[0])"), vec!["720".to_string()]);
    }

    struct MockHost { log: alloc::vec::Vec<String> }
    impl Host for MockHost {
        fn net_connect(&mut self, port: i64) -> i64 { self.log.push(alloc::format!("connect {}", port)); 7 }
        fn net_send(&mut self, fd: i64, msg: &str) -> i64 { self.log.push(alloc::format!("send {} {}", fd, msg)); msg.len() as i64 }
        fn net_recv_line(&mut self, fd: i64) -> String { self.log.push(alloc::format!("recv {}", fd)); "OK".to_string() }
        fn net_close(&mut self, fd: i64) -> i64 { self.log.push(alloc::format!("close {}", fd)); 0 }
    }

    #[test]
    fn net_builtins_via_host() {
        let mut h = MockHost { log: alloc::vec::Vec::new() };
        let src = "let fd = net_connect(19100)\nlet n = net_send(fd, \"hi\")\nlet r = net_recv_line(fd)\nnet_close(fd)\nprint(r)";
        let o = run_with_host(src, 1_000_000, &mut h).unwrap();
        assert_eq!(o.stdout, alloc::vec!["OK".to_string()]);
        assert_eq!(h.log, alloc::vec![
            "connect 19100".to_string(), "send 7 hi".to_string(), "recv 7".to_string(), "close 7".to_string()]);
    }

    #[test]
    fn div_by_zero_errors() { assert!(matches!(run("print(1 / 0)", 1000), Err(OpalError::Runtime(_)))); }

    #[test]
    fn dict_missing_key_errors() { assert!(matches!(run("let d = {\"a\": 1} print(d[\"z\"])", 1000), Err(OpalError::Runtime(_)))); }
}
