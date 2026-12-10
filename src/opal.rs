//! Opal — the Python-like, bytecode-interpreted language of the easy family.
//!
//! Unlike the compiled languages (Flint/Basalt…), Opal is a **stack-based bytecode
//! VM**: source → bytecode → run. This is the "dynamic, interpreted" tier of the
//! mineral family (Opal = iridescent, many-faceted, dynamic). It is deliberately a
//! small but genuine VM: integers, variables, arithmetic/comparison, `if/elif/else`,
//! `while`, `print`, and comments. Everything is dynamically typed (all values are
//! i64 words in this v0; a value-tagged heap can come later).
//!
//! Design (no_std): a `Vec<u8>`-free, `Vec<Instr>` program; a value stack; a slot
//! array for locals; a `print` builtin. The VM is what a Python-like runtime is:
//! read instructions, mutate an operand stack — no machine code, no cranelift.
//!
//! Syntax (indentation-free, braces for blocks — a scripting surface we control):
//! ```opal
//! # comment
//! let x = 1 + 2 * 3
//! x = x + 1
//! if x > 5 { print(x) } else { print(0) }
//! while x > 0 { x = x - 1 }
//! print(x)
//! ```
//! (Braces rather than significant indentation keep the v0 lexer simple; Python-like
//! *semantics* with a brace surface. Significant-indent is a later refinement.)

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instr {
    Push(i64),        // push literal
    Load(u16),        // push slot
    Store(u16),       // pop -> slot
    Add, Sub, Mul, Div, Rem,
    Eq, Ne, Lt, Gt, Le, Ge,
    Neg,              // unary minus
    Jmp(u32),         // pc <- target
    Jz(u32),          // pop; if 0 pc <- target
    Print,            // pop & print (to injected sink)
    Halt,             // stop; pops result as exit code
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
    Ident(String),
    Let, If, Else, Elif, While, Print, True, False,
    Plus, Minus, Star, Slash, Percent,
    EqEq, Ne, Lt, Gt, Le, Ge, Assign,
    LParen, RParen, LBrace, RBrace,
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
            b'{' => { out.push(Tok::LBrace); i += 1; }
            b'}' => { out.push(Tok::RBrace); i += 1; }
            b'-' => { out.push(Tok::Minus); i += 1; }
            b'=' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::EqEq); i += 2; }
            b'=' => { out.push(Tok::Assign); i += 1; }
            b'!' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ne); i += 2; }
            b'<' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Le); i += 2; }
            b'>' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ge); i += 2; }
            b'<' => { out.push(Tok::Lt); i += 1; }
            b'>' => { out.push(Tok::Gt); i += 1; }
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
                    "while" => Tok::While, "print" => Tok::Print,
                    "true" => Tok::True, "false" => Tok::False,
                    _ => Tok::Ident(w.to_string()),
                });
            }
            _ => return Err(OpalError::Lex(format!("unexpected byte 0x{:02x}", c))),
        }
    }
    Ok(out)
}

// ---------------- compiler ----------------
struct Compiler {
    code: Vec<Instr>,
    /// name -> slot index
    slots: BTreeMap<String, u16>,
    next_slot: u16,
}

struct Parser {
    t: Vec<Tok>,
    i: usize,
}

impl Compiler {
    fn slot(&mut self, name: &str) -> u16 {
        if let Some(s) = self.slots.get(name) { return *s; }
        let s = self.next_slot;
        self.next_slot += 1;
        self.slots.insert(name.to_string(), s);
        s
    }
    fn emit(&mut self, ins: Instr) -> usize { self.code.push(ins); self.code.len() - 1 }
}

impl Parser {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<Tok> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat(&mut self, w: &Tok) -> Result<(), OpalError> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) }
        else { Err(OpalError::Parse(format!("expected {:?}, got {:?}", w, self.peek()))) }
    }
}

fn compile(src: &str) -> Result<(Vec<Instr>, u16, BTreeMap<String, u16>), OpalError> {
    let toks = lex(src)?;
    let mut p = Parser { t: toks, i: 0 };
    let mut c = Compiler { code: Vec::new(), slots: BTreeMap::new(), next_slot: 0 };
    let mut stmts = 0;
    while p.peek().is_some() { stmt(&mut p, &mut c)?; stmts += 1; }
    if stmts == 0 { return Err(OpalError::Parse("empty program".into())); }
    // default: leave 0 on stack as exit code, then Halt
    c.code.push(Instr::Push(0));
    c.code.push(Instr::Halt);
    let slots = c.slots.clone();
    Ok((c.code, c.next_slot, slots))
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
            p.i += 1;
            p.eat(&Tok::LParen)?;
            expr(p, c)?;
            p.eat(&Tok::RParen)?;
            c.emit(Instr::Print);
            Ok(())
        }
        Some(Tok::If) => {
            p.i += 1;
            let end_jmps = compile_if(p, c)?;
            patch_all(c, &end_jmps);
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
            // assignment `x = expr`
            p.i += 1;
            p.eat(&Tok::Assign)?;
            expr(p, c)?;
            let s = c.slot(&name);
            c.emit(Instr::Store(s));
            Ok(())
        }
        o => Err(OpalError::Parse(format!("unexpected statement start {:?}", o))),
    }
}

/// Compile an `if/elif/else` chain. Returns the list of Jmp instruction indices
/// that must all be pointed at the common end after the chain is compiled.
fn compile_if(p: &mut Parser, c: &mut Compiler) -> Result<Vec<usize>, OpalError> {
    // precondition: `if` already consumed; parse condition + then-block
    expr(p, c)?;
    let jz = c.emit(Instr::Jz(0));
    p.eat(&Tok::LBrace)?;
    while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
    p.eat(&Tok::RBrace)?;
    let mut end_jmps: Vec<usize> = Vec::new();
    match p.peek().cloned() {
        Some(Tok::Elif) => {
            end_jmps.push(c.emit(Instr::Jmp(0)));
            let else_target = c.code.len() as u32;
            if let Instr::Jz(t) = &mut c.code[jz] { *t = else_target; }
            p.i += 1; // consume elif -> compiled as a nested if
            let mut more = compile_if(p, c)?;
            end_jmps.append(&mut more);
        }
        Some(Tok::Else) => {
            end_jmps.push(c.emit(Instr::Jmp(0)));
            let else_target = c.code.len() as u32;
            if let Instr::Jz(t) = &mut c.code[jz] { *t = else_target; }
            p.i += 1; // consume else
            p.eat(&Tok::LBrace)?;
            while p.peek() != Some(&Tok::RBrace) { stmt(p, c)?; }
            p.eat(&Tok::RBrace)?;
        }
        _ => {
            let end = c.code.len() as u32;
            if let Instr::Jz(t) = &mut c.code[jz] { *t = end; }
        }
    }
    Ok(end_jmps)
}

fn patch_all(c: &mut Compiler, jmps: &[usize]) {
    let end = c.code.len() as u32;
    for &j in jmps {
        if let Instr::Jmp(t) = &mut c.code[j] { *t = end; }
    }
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
        Some(Tok::Int(v)) => { c.emit(Instr::Push(v)); Ok(()) }
        Some(Tok::True) => { c.emit(Instr::Push(1)); Ok(()) }
        Some(Tok::False) => { c.emit(Instr::Push(0)); Ok(()) }
        Some(Tok::LParen) => { expr(p, c)?; p.eat(&Tok::RParen)?; Ok(()) }
        Some(Tok::Ident(name)) => { let s = c.slot(&name); c.emit(Instr::Load(s)); Ok(()) }
        o => Err(OpalError::Parse(format!("expected expression, got {:?}", o))),
    }
}

/// Result of running an Opal program.
pub struct RunOutput {
    pub exit: i64,
    /// everything `print` wrote, in order.
    pub stdout: Vec<String>,
}

/// The Opal VM: a value stack + a locals slot array, executing bytecode.
pub struct Vm {
    stack: Vec<i64>,
    slots: Vec<i64>,
    out: Vec<String>,
}

impl Vm {
    pub fn new(nslots: u16) -> Self { Vm { stack: Vec::new(), slots: alloc::vec![0; nslots as usize], out: Vec::new() } }

    /// Execute a compiled program. `max_steps` guards against runaway loops.
    pub fn run(mut self, code: &[Instr], max_steps: u64) -> Result<RunOutput, OpalError> {
        let mut pc = 0usize;
        let mut steps = 0u64;
        let mut exit = 0i64;
        loop {
            steps += 1;
            if steps > max_steps { return Err(OpalError::Runtime("step limit exceeded".into())); }
            let ins = *code.get(pc).ok_or_else(|| OpalError::Runtime("pc out of range".into()))?;
            pc += 1;
            match ins {
                Instr::Push(v) => self.stack.push(v),
                Instr::Load(s) => self.stack.push(*self.slots.get(s as usize).unwrap_or(&0)),
                Instr::Store(s) => {
                    let v = self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into()))?;
                    if (s as usize) < self.slots.len() { self.slots[s as usize] = v; }
                }
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Rem
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                    let b = self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into()))?;
                    let a = self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into()))?;
                    let v = match ins {
                        Instr::Add => a.wrapping_add(b), Instr::Sub => a.wrapping_sub(b), Instr::Mul => a.wrapping_mul(b),
                        Instr::Div => if b == 0 { return Err(OpalError::Runtime("division by zero".into())); } else { a / b },
                        Instr::Rem => if b == 0 { return Err(OpalError::Runtime("division by zero".into())); } else { a % b },
                        Instr::Eq => (a == b) as i64, Instr::Ne => (a != b) as i64,
                        Instr::Lt => (a < b) as i64, Instr::Gt => (a > b) as i64,
                        Instr::Le => (a <= b) as i64, Instr::Ge => (a >= b) as i64,
                        _ => unreachable!(),
                    };
                    self.stack.push(v);
                }
                Instr::Neg => { let a = self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into()))?; self.stack.push(-a); }
                Instr::Jmp(t) => pc = t as usize,
                Instr::Jz(t) => { let c = self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into()))?; if c == 0 { pc = t as usize; } }
                Instr::Print => {
                    let v = self.stack.pop().ok_or_else(|| OpalError::Runtime("stack underflow".into()))?;
                    self.out.push(format!("{}", v));
                }
                Instr::Halt => { exit = self.stack.pop().unwrap_or(0); break; }
            }
        }
        Ok(RunOutput { exit, stdout: self.out })
    }
}

/// Compile + run source in one call.
pub fn run(src: &str, max_steps: u64) -> Result<RunOutput, OpalError> {
    let (code, nslots, _slots) = compile(src)?;
    Vm::new(nslots).run(&code, max_steps)
}

/// Compile to bytecode (for inspection / a `--opal-disasm` demo).
pub fn compile_to_bytecode(src: &str) -> Result<(Vec<Instr>, u16), OpalError> {
    let (code, n, _) = compile(src)?;
    Ok((code, n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn arithmetic_and_print() {
        let o = run("print(1 + 2 * 3) print((1 + 2) * 3)", 10_000).unwrap();
        assert_eq!(o.stdout, vec!["7".to_string(), "9".to_string()]);
    }

    #[test]
    fn variables_and_while() {
        let o = run("let s = 0 let i = 1 while i <= 5 { s = s + i i = i + 1 } print(s)", 100_000).unwrap();
        assert_eq!(o.stdout, vec!["15".to_string()]);
    }

    #[test]
    fn if_elif_else() {
        let o = run("let x = 2 if x == 1 { print(10) } else { print(20) }", 10_000).unwrap();
        assert_eq!(o.stdout, vec!["20".to_string()]);
        let o2 = run("let x = 0 if x == 1 { print(1) } elif x == 0 { print(2) } else { print(3) }", 10_000).unwrap();
        assert_eq!(o2.stdout, vec!["2".to_string()]);
    }

    #[test]
    fn comparison_ops() {
        let o = run("print(3 < 5) print(3 >= 5) print(4 != 4)", 10_000).unwrap();
        assert_eq!(o.stdout, vec!["1".to_string(), "0".to_string(), "0".to_string()]);
    }

    #[test]
    fn div_by_zero_errors() {
        assert!(matches!(run("print(1 / 0)", 1000), Err(OpalError::Runtime(_))));
    }

    #[test]
    fn step_limit_stops_infinite_loop() {
        assert!(matches!(run("while 1 { }", 1000), Err(OpalError::Runtime(_))));
    }

    #[test]
    fn factorial() {
        // 10! = 3628800
        let o = run("let n = 10 let r = 1 while n > 1 { r = r * n n = n - 1 } print(r)", 1_000_000).unwrap();
        assert_eq!(o.stdout, vec!["3628800".to_string()]);
    }
}
