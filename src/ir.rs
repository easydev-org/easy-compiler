//! The Geode-side execution machinery: the shared `Instr` IR, its **interpreter**,
//! and the language frontends that compile to it. NONE of this is in Nodule: Nodule
//! is only runtime *services* (heaps/GC/mailbox). The interpreter here drives those
//! services — it is the *dev-mode* engine (Geode). AOT/release mode lowers the same
//! IR to native code (`jit::compile`) and calls Nodule's services directly.

use crate::managed::GcPolicy;
use crate::nodule::{Nodule, V};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The shared core IR every frontend compiles to. Interpreted by Geode (dev) or
/// lowered to native by the JIT/AOT codegen (release).
#[derive(Clone, Debug, PartialEq)]
pub enum Instr {
    PushInt(i64),
    PushBool(bool),
    PushStr(String),
    Alloc(u32, u8),
    Pop,
    Stash(u16),
    Load(u16),
    HeapCount,
    Collect,
    Add, Sub, Mul, Div, Mod,
    Eq, Ne, Lt, Gt, Le, Ge,
    Neg,
    Jmp(u32),
    Jz(u32),
    Send(u32),
    Recv,
    Print,
    Halt,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExecError { Type(String), Underflow, Domain(String) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum DState { Ready, Blocked, Done }

/// A domain's *execution* state (program + stack + pc), on top of Nodule's resources.
struct Exec {
    program: Vec<Instr>,
    pc: usize,
    stack: Vec<V>,
    locals: Vec<V>,
    state: DState,
    /// domain id in the underlying Nodule
    dom: usize,
}

/// Geode's interpreter over a set of Nodule domains.
pub struct Interp {
    pub rt: Nodule,
    execs: Vec<Exec>,
    steps: u64,
    max_steps: u64,
}

impl Interp {
    pub fn new(max_steps: u64) -> Self { Interp { rt: Nodule::new(), execs: Vec::new(), steps: 0, max_steps } }

    pub fn count(&self) -> usize { self.execs.len() }
    pub fn domain_name(&self, i: usize) -> String { self.rt.domains[self.execs[i].dom].name.clone() }
    pub fn output(&self, i: usize) -> Vec<String> { self.rt.output(self.execs[i].dom) }
    pub fn all_output(&self) -> Vec<String> { self.rt.all_output() }
    pub fn policy(&self, i: usize) -> Option<GcPolicy> { self.rt.policy(self.execs[i].dom) }
    pub fn stack_last(&self, i: usize) -> Option<&V> { self.execs[i].stack.last() }

    /// Spawn a new executed domain backed by a fresh Nodule domain.
    pub fn spawn(&mut self, name: &str, policy: GcPolicy, nlocals: u16, program: Vec<Instr>) -> usize {
        let dom = self.rt.spawn(name, policy);
        self.execs.push(Exec { program, pc: 0, stack: Vec::new(), locals: alloc::vec![V::Int(0); nlocals as usize], state: DState::Ready, dom });
        self.execs.len() - 1
    }

    pub fn send(&mut self, to: usize, v: V) { let dom = self.execs[to].dom; self.rt.send(dom, v); }

    pub fn run(&mut self) -> Result<(), ExecError> {
        loop {
            let mut all_done = true;
            for i in 0..self.execs.len() {
                if matches!(self.execs[i].state, DState::Done) { continue; }
                all_done = false;
                self.run_domain(i)?;
            }
            if all_done { return Ok(()); }
            if self.steps >= self.max_steps { return Ok(()); }
        }
    }

    fn run_domain(&mut self, id: usize) -> Result<(), ExecError> {
        let mut slice = 0;
        loop {
            if self.steps >= self.max_steps { return Ok(()); }
            self.steps += 1;
            slice += 1;
            let e = &mut self.execs[id];
            if matches!(e.state, DState::Done) { return Ok(()); }
            if e.state == DState::Blocked { return Ok(()); }
            let ins = match e.program.get(e.pc).cloned() { Some(x) => x, None => { e.state = DState::Done; return Ok(()); } };
            e.pc += 1;
            match ins {
                Instr::PushInt(v) => e.stack.push(V::Int(v)),
                Instr::PushBool(b) => e.stack.push(V::Bool(b)),
                Instr::PushStr(s) => e.stack.push(V::Str(s)),
                Instr::Alloc(tag, n) => {
                    let mut kids = Vec::new();
                    for _ in 0..n { if let Some(V::Obj(h)) = e.stack.pop() { kids.push(h); } }
                    let dom = e.dom;
                    let h = self.rt.alloc(dom, tag, kids).ok_or_else(|| ExecError::Domain("alloc".into()))?;
                    self.execs[id].stack.push(V::Obj(h));
                }
                Instr::Pop => { let _ = e.stack.pop(); }
                Instr::Stash(slot) => { let v = e.stack.last().cloned().ok_or(ExecError::Underflow)?; if (slot as usize) < e.locals.len() { e.locals[slot as usize] = v; } }
                Instr::Load(slot) => { let v = e.locals.get(slot as usize).cloned().unwrap_or(V::Int(0)); e.stack.push(v); }
                Instr::HeapCount => { let c = self.rt.live_count(e.dom) as i64; self.execs[id].stack.push(V::Int(c)); }
                Instr::Collect => {
                    let roots: Vec<crate::managed::Handle> = e.stack.iter().filter_map(|v| if let V::Obj(h) = v { Some(*h) } else { None }).collect();
                    let dom = e.dom; self.rt.collect(dom, &roots);
                }
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                    let b = e.stack.pop().ok_or(ExecError::Underflow)?.as_int()?;
                    let a = e.stack.pop().ok_or(ExecError::Underflow)?.as_int()?;
                    let r = match ins {
                        Instr::Add => a.wrapping_add(b), Instr::Sub => a.wrapping_sub(b), Instr::Mul => a.wrapping_mul(b),
                        Instr::Div => { if b == 0 { return Err(ExecError::Type("div0".into())); } a / b }
                        _ => { if b == 0 { return Err(ExecError::Type("mod0".into())); } a % b }
                    };
                    e.stack.push(V::Int(r));
                }
                Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                    let b = e.stack.pop().ok_or(ExecError::Underflow)?.as_int()?;
                    let a = e.stack.pop().ok_or(ExecError::Underflow)?.as_int()?;
                    let r = match ins { Instr::Eq => a == b, Instr::Ne => a != b, Instr::Lt => a < b, Instr::Gt => a > b, Instr::Le => a <= b, _ => a >= b };
                    e.stack.push(V::Bool(r));
                }
                Instr::Neg => { let a = e.stack.pop().ok_or(ExecError::Underflow)?.as_int()?; e.stack.push(V::Int(-a)); }
                Instr::Jmp(t) => e.pc = t as usize,
                Instr::Jz(t) => { let c = e.stack.pop().ok_or(ExecError::Underflow)?; if !c.truthy() { e.pc = t as usize; } }
                Instr::Send(to) => {
                    let v = e.stack.pop().ok_or(ExecError::Underflow)?;
                    let dom = self.execs[to as usize].dom;
                    self.rt.send(dom, v);
                    if matches!(self.execs[to as usize].state, DState::Blocked) { self.execs[to as usize].state = DState::Ready; }
                }
                Instr::Recv => {
                    let dom = e.dom;
                    if let Some(v) = self.rt.recv(dom) { self.execs[id].stack.push(v); }
                    else { self.execs[id].pc -= 1; self.execs[id].state = DState::Blocked; return Ok(()); }
                }
                Instr::Print => { let v = e.stack.pop().ok_or(ExecError::Underflow)?; let dom = e.dom; self.rt.emit(dom, v.display()); }
                Instr::Halt => { e.state = DState::Done; return Ok(()); }
            }
            if slice >= 64 { return Ok(()); }
        }
    }
}

impl V {
    fn truthy(&self) -> bool {
        match self { V::Int(i) => *i != 0, V::Bool(b) => *b, V::Str(s) => !s.is_empty(), V::Obj(_) => true }
    }
    fn as_int(&self) -> Result<i64, ExecError> {
        match self { V::Int(i) => Ok(*i), V::Bool(b) => Ok(*b as i64), _ => Err(ExecError::Type("expected int".into())) }
    }
}

// ---- frontends (Geode/toolchain side) ----
mod mini {
    use super::Instr;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    #[derive(Clone, Debug, PartialEq)]
    enum Tk { Int(i64), Str(String), Id(String), Op(String) }

    fn lex(src: &str) -> Vec<Tk> {
        let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_whitespace() { i += 1; continue; }
            if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
            if c.is_ascii_digit() { let s=i; while i<b.len()&&b[i].is_ascii_digit(){i+=1;} o.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().unwrap())); continue; }
            if c == b'"' { i+=1; let s=i; while i<b.len()&&b[i]!=b'"'{i+=1;} o.push(Tk::Str(core::str::from_utf8(&b[s..i]).unwrap().to_string())); i+=1; continue; }
            if c.is_ascii_alphabetic() || c == b'_' { let s=i; while i<b.len()&&(b[i].is_ascii_alphanumeric()||b[i]==b'_'){i+=1;} o.push(Tk::Id(core::str::from_utf8(&b[s..i]).unwrap().to_string())); continue; }
            if c == b'=' && i+1 < b.len() && b[i+1]==b'=' { o.push(Tk::Op("==".into())); i+=2; continue; }
            if c == b'!' && i+1 < b.len() && b[i+1]==b'=' { o.push(Tk::Op("!=".into())); i+=2; continue; }
            if c == b'<' && i+1 < b.len() && b[i+1]==b'=' { o.push(Tk::Op("<=".into())); i+=2; continue; }
            if c == b'>' && i+1 < b.len() && b[i+1]==b'=' { o.push(Tk::Op(">=".into())); i+=2; continue; }
            match c {
                b'<' => { o.push(Tk::Op("<".into())); i+=1; } b'>' => { o.push(Tk::Op(">".into())); i+=1; }
                b'+' => { o.push(Tk::Op("+".into())); i+=1; } b'-' => { o.push(Tk::Op("-".into())); i+=1; }
                b'*' => { o.push(Tk::Op("*".into())); i+=1; } b'/' => { o.push(Tk::Op("/".into())); i+=1; }
                b'%' => { o.push(Tk::Op("%".into())); i+=1; } b'(' => { o.push(Tk::Op("(".into())); i+=1; }
                b')' => { o.push(Tk::Op(")".into())); i+=1; } b'{' => { o.push(Tk::Op("{".into())); i+=1; }
                b'}' => { o.push(Tk::Op("}".into())); i+=1; } b';' => { o.push(Tk::Op(";".into())); i+=1; }
                b',' => { o.push(Tk::Op(",".into())); i+=1; } b'=' => { o.push(Tk::Op("=".into())); i+=1; }
                _ => { i+=1; }
            }
        }
        o
    }

    pub struct Dialect { pub print_kw: &'static str }

    struct Cx<'a> { toks: &'a [Tk], code: Vec<Instr>, nlocals: u16, slots: Vec<(String, u16)>, print_kw: &'static str }

    pub fn compile(src: &str, d: &Dialect) -> Result<(u16, Vec<Instr>), String> {
        let toks = lex(src);
        let mut cx = Cx { toks: &toks, code: Vec::new(), nlocals: 0, slots: Vec::new(), print_kw: d.print_kw };
        let mut p = 0usize;
        while p < cx.toks.len() { p = stmt(&mut cx, p)?; }
        cx.code.push(Instr::Halt);
        Ok((cx.nlocals, cx.code))
    }

    /// Compile statements until `}` or end. Returns new position.
    fn block(cx: &mut Cx, mut p: usize) -> Result<usize, String> {
        loop {
            match cx.toks.get(p) {
                None => return Ok(p),
                Some(Tk::Op(o)) if o == "}" => return Ok(p + 1),
                _ => p = stmt(cx, p)?,
            }
        }
    }

    fn stmt(cx: &mut Cx, p: usize) -> Result<usize, String> {
        match cx.toks.get(p) {
            Some(Tk::Id(w)) if w == "if" => {
                let mut p = p + 1;
                p = cmp_expr(cx, p)?;                    // condition on stack
                let jz = cx.code.len(); cx.code.push(Instr::Jz(0));
                p = expect(cx, p, "{")?;                 // '{'
                p = block(cx, p)?;
                let mut end_jmps: Vec<usize> = Vec::new();
                if matches!(cx.toks.get(p), Some(Tk::Id(k)) if k == "else") {
                    end_jmps.push(cx.code.len()); cx.code.push(Instr::Jmp(0));
                    let here = cx.code.len() as u32;
                    if let Instr::Jz(t) = &mut cx.code[jz] { *t = here; }
                    p += 1;
                    if matches!(cx.toks.get(p), Some(Tk::Id(k)) if k == "if") {
                        p = stmt(cx, p)?;                // else if -> nested if handles its own end
                    } else {
                        p = expect(cx, p, "{")?; p = block(cx, p)?;
                    }
                } else {
                    let here = cx.code.len() as u32;
                    if let Instr::Jz(t) = &mut cx.code[jz] { *t = here; }
                }
                let end = cx.code.len() as u32;
                for j in end_jmps { if let Instr::Jmp(t) = &mut cx.code[j] { *t = end; } }
                Ok(p)
            }
            Some(Tk::Id(w)) if w == "while" => {
                let head = cx.code.len() as u32;
                let mut p = cmp_expr(cx, p + 1)?;
                let jz = cx.code.len(); cx.code.push(Instr::Jz(0));
                p = expect(cx, p, "{")?; p = block(cx, p)?;
                cx.code.push(Instr::Jmp(head));
                let end = cx.code.len() as u32;
                if let Instr::Jz(t) = &mut cx.code[jz] { *t = end; }
                Ok(p)
            }
            Some(Tk::Id(w)) if w == cx.print_kw || w == "print" => {
                let mut p = p + 1;
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == "(") { p += 1; }
                p = cmp_expr(cx, p)?;
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == ")") { p += 1; }
                cx.code.push(Instr::Print); Ok(p)
            }
            Some(Tk::Id(w)) if w == "let" || w == "var" || w == "val" => {
                let mut p = p + 1;
                let name = match cx.toks.get(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("name expected".into()) };
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == "=") { p += 1; }
                p = cmp_expr(cx, p)?;
                let slot = cx.nlocals; cx.nlocals += 1; cx.slots.push((name, slot)); cx.code.push(Instr::Stash(slot)); cx.code.push(Instr::Pop); Ok(p)
            }
            Some(Tk::Id(w)) if w == "send" => {
                let mut p = p + 1; p = cmp_expr(cx, p)?;
                if let Some(Tk::Id(k)) = cx.toks.get(p) { if k == "to" { p += 1; } }
                let to = match cx.toks.get(p) { Some(Tk::Int(n)) => { p += 1; *n as u32 }, _ => 0 };
                cx.code.push(Instr::Send(to)); Ok(p)
            }
            Some(Tk::Id(w)) if w == "recv" => {
                let mut p = p + 1;
                let name = match cx.toks.get(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("recv name".into()) };
                cx.code.push(Instr::Recv); let slot = cx.nlocals; cx.nlocals += 1; cx.slots.push((name, slot)); cx.code.push(Instr::Stash(slot)); cx.code.push(Instr::Pop); Ok(p)
            }
            Some(Tk::Id(name)) => {
                // assignment `name = expr` (to an existing local slot)
                if matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == "=") {
                    let name = name.clone();
                    let mut q = p + 2;
                    q = cmp_expr(cx, q)?;
                    match cx.slots.iter().rev().find(|(x, _)| x == &name) {
                        Some((_, slot)) => { cx.code.push(Instr::Stash(*slot)); cx.code.push(Instr::Pop); },
                        None => { let slot = cx.nlocals; cx.nlocals += 1; cx.slots.push((name, slot)); cx.code.push(Instr::Stash(slot)); cx.code.push(Instr::Pop); }
                    }
                    Ok(q)
                } else { Ok(p + 1) }
            }
            Some(Tk::Op(o)) if o == "{" => { let p = p + 1; block(cx, p) }  // bare block
            Some(Tk::Op(o)) if o == "}" => Ok(p),   // shouldn't happen at top
            _ => Ok(p + 1),
        }
    }

    fn expect(cx: &mut Cx, p: usize, op: &str) -> Result<usize, String> {
        match cx.toks.get(p) { Some(Tk::Op(o)) if o == op => Ok(p + 1), o => Err(alloc::format!("expected `{}`, got {:?}", op, o)) }
    }

    /// comparison level: expr (==|!=|<|>|<=|>=) expr
    fn cmp_expr(cx: &mut Cx, p: usize) -> Result<usize, String> {
        let mut p = expr(cx, p)?;
        let ins = match cx.toks.get(p) {
            Some(Tk::Op(o)) => match o.as_str() { "==" => Some(Instr::Eq), "!=" => Some(Instr::Ne), "<" => Some(Instr::Lt), ">" => Some(Instr::Gt), "<=" => Some(Instr::Le), ">=" => Some(Instr::Ge), _ => None },
            _ => None,
        };
        if let Some(i) = ins { p += 1; p = expr(cx, p)?; cx.code.push(i); }
        Ok(p)
    }
    fn expr(cx: &mut Cx, mut p: usize) -> Result<usize, String> {
        p = term(cx, p)?;
        loop {
            let ins = match cx.toks.get(p) { Some(Tk::Op(o)) => match o.as_str() { "+" => Some(Instr::Add), "-" => Some(Instr::Sub), _ => None }, _ => None };
            match ins { Some(i) => { p += 1; p = term(cx, p)?; cx.code.push(i); } None => break }
        }
        Ok(p)
    }
    fn term(cx: &mut Cx, mut p: usize) -> Result<usize, String> {
        p = factor(cx, p)?;
        loop {
            let ins = match cx.toks.get(p) { Some(Tk::Op(o)) => match o.as_str() { "*" => Some(Instr::Mul), "/" => Some(Instr::Div), "%" => Some(Instr::Mod), _ => None }, _ => None };
            match ins { Some(i) => { p += 1; p = factor(cx, p)?; cx.code.push(i); } None => break }
        }
        Ok(p)
    }
    fn factor(cx: &mut Cx, p: usize) -> Result<usize, String> {
        match cx.toks.get(p) {
            Some(Tk::Int(v)) => { cx.code.push(Instr::PushInt(*v)); Ok(p + 1) }
            Some(Tk::Str(sv)) => { cx.code.push(Instr::PushStr(sv.clone())); Ok(p + 1) }
            Some(Tk::Op(o)) if o == "(" => { let p2 = cmp_expr(cx, p + 1)?; Ok(expect(cx, p2, ")")?) }
            Some(Tk::Op(o)) if o == "-" => { let p2 = factor(cx, p + 1)?; cx.code.push(Instr::Neg); Ok(p2) }
            Some(Tk::Id(n)) => { let n2 = n.clone(); match cx.slots.iter().rev().find(|(x,_)| x==&n2) { Some((_,s)) => cx.code.push(Instr::Load(*s)), None => cx.code.push(Instr::PushInt(0)) } Ok(p + 1) }
            _ => { cx.code.push(Instr::PushInt(0)); Ok(p + 1) }
        }
    }
}

pub fn compile_golike(src: &str) -> Result<(u16, Vec<Instr>), String> { mini::compile(src, &mini::Dialect { print_kw: "print" }) }
pub fn compile_kotlinlike(src: &str) -> Result<(u16, Vec<Instr>), String> { mini::compile(src, &mini::Dialect { print_kw: "println" }) }
pub fn compile_dartlike(src: &str) -> Result<(u16, Vec<Instr>), String> { mini::compile(src, &mini::Dialect { print_kw: "write" }) }

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn interp_runs_numeric() {
        let (n, c) = compile_golike("print(1 + 2 * 3)").unwrap();
        let mut it = Interp::new(100_000);
        let id = it.spawn("g", GcPolicy::MarkSweep, n, c);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["7".to_string()]);
    }

    #[test]
    fn three_languages_one_interp() {
        let (n1, c1) = compile_golike("print(6 * 7)").unwrap();
        let (n2, c2) = compile_kotlinlike("println(10 - 3)").unwrap();
        let (n3, c3) = compile_dartlike("write(2 + 2)").unwrap();
        let mut it = Interp::new(100_000);
        it.spawn("go", GcPolicy::MarkSweep, n1, c1);
        it.spawn("kt", GcPolicy::RefcountCycle, n2, c2);
        it.spawn("dart", GcPolicy::Generational, n3, c3);
        it.run().unwrap();
        let all = it.all_output();
        assert!(all.contains(&"42".to_string()) && all.contains(&"7".to_string()) && all.contains(&"4".to_string()));
    }

    #[test]
    fn if_else_and_while() {
        // if/else
        let (n, c) = compile_golike("let x = 3\nif x > 2 { print(100) } else { print(200) }").unwrap();
        let mut it = Interp::new(100_000);
        let id = it.spawn("g", GcPolicy::MarkSweep, n, c);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["100".to_string()]);
        // while loop: sum 1..=5 = 15
        let (n2, c2) = compile_golike("let s = 0\nlet i = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s)").unwrap();
        let dbg = c2.clone();
        let mut it2 = Interp::new(1_000_000);
        let id2 = it2.spawn("g", GcPolicy::MarkSweep, n2, c2);
        it2.run().unwrap();
        assert_eq!(it2.output(id2), vec!["15".to_string()], "prog: {:?}", dbg);
    }

    #[test]
    fn cross_domain_message() {
        let (n0, c0) = compile_golike("recv got\nprint(got + 1)").unwrap();
        let (n1, c1) = compile_kotlinlike("send 41 to 0\nprintln(0)").unwrap();
        let mut it = Interp::new(100_000);
        it.spawn("go", GcPolicy::MarkSweep, n0, c0);
        it.spawn("kt", GcPolicy::RefcountCycle, n1, c1);
        it.run().unwrap();
        assert_eq!(it.output(0), vec!["42".to_string()]);
    }

    #[test]
    fn per_domain_gc_isolated() {
        let code_a = vec![Instr::Alloc(1, 0), Instr::Alloc(1, 0), Instr::Pop, Instr::Pop, Instr::Collect, Instr::HeapCount, Instr::Print, Instr::Halt];
        let code_b = vec![Instr::PushInt(9), Instr::Alloc(1, 0), Instr::HeapCount, Instr::Print, Instr::Halt];
        let mut it = Interp::new(1000);
        let a = it.spawn("a", GcPolicy::MarkSweep, 0, code_a);
        let b = it.spawn("b", GcPolicy::MarkSweep, 0, code_b);
        it.run().unwrap();
        assert_eq!(it.output(a), vec!["0".to_string()]);
        assert_eq!(it.output(b), vec!["1".to_string()]);
    }
}
