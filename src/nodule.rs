//! Nodule — the family's shared runtime core: a **multi-domain** managed VM.
//!
//! This is the concrete embodiment of `docs/vm-multidomain.md`: the unit is a
//! **Domain** = { its own `managed::Heap`, its own GC policy, its own mailbox, its
//! own program/stack }. Different languages are just different **frontends** that
//! compile to the same core `Instr` IR and run on this one VM. Cross-domain
//! communication is **message passing** (no shared mutable pointers), which is what
//! lets a JVM-like "one big domain" and a BEAM-like "many small domains" live in
//! the same runtime.
//!
//! Scope of this v0: the shared *embedded* runtime (R2 in docs/languages.md) — a
//! bytecode VM with per-domain heaps/GC/mailboxes. (R3's heavy VM reuses the same
//! Domain/IR model and adds a JIT tier; that tier is future work.)

use crate::managed::{GcPolicy, Handle, Heap};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A dynamic value in the VM. Heap objects are referenced by `Handle` (per-domain).
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Int(i64),
    Bool(bool),
    Str(String),
    Obj(Handle),
}

impl V {
    fn truthy(&self) -> bool {
        match self { V::Int(i) => *i != 0, V::Bool(b) => *b, V::Str(s) => !s.is_empty(), V::Obj(_) => true }
    }
    fn as_int(&self) -> Result<i64, NoduleError> {
        match self { V::Int(i) => Ok(*i), V::Bool(b) => Ok(*b as i64), _ => Err(NoduleError::Type("expected int".into())) }
    }
    pub fn display(&self) -> String {
        match self { V::Int(i) => format!("{}", i), V::Bool(b) => (if *b {"true"} else {"false"}).to_string(), V::Str(s) => s.clone(), V::Obj(h) => format!("obj#{}", h.0) }
    }
}

/// The shared core IR every Nodule frontend compiles to.
#[derive(Clone, Debug, PartialEq)]
pub enum Instr {
    PushInt(i64),
    PushBool(bool),
    PushStr(String),
    /// allocate a heap object with `tag` (children = handles popped below pushed args);
    /// pushes an `Obj` handle. `nchildren` child handles are popped from the stack.
    Alloc(u32, u8),
    /// discard top of stack
    Pop,
    /// store top of stack into local slot (keeps it on stack too)
    Stash(u16),
    /// push local slot
    Load(u16),
    /// push this domain's live heap-object count
    HeapCount,
    /// run this domain's GC with the current value stack's handles as roots
    Collect,
    Add, Sub, Mul, Div, Mod,
    Eq, Ne, Lt, Gt, Le, Ge,
    Neg,
    Jmp(u32),
    Jz(u32),
    /// pop value, send to domain `<id>`
    Send(u32),
    /// pop a value from own mailbox (blocks/yields if empty), push it
    Recv,
    Print,
    Halt,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NoduleError { Type(String), Underflow, PcRange, Domain(String) }

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum DState { Ready, Blocked, Done }

/// One isolated execution context: own heap, GC, mailbox, program, stack.
pub struct Domain {
    pub name: String,
    pub heap: Heap,
    pub policy: GcPolicy,
    pub program: Vec<Instr>,
    pub pc: usize,
    pub stack: Vec<V>,
    pub locals: Vec<V>,
    pub mailbox: Vec<V>,
    pub out: Vec<String>,
    state: DState,
}

/// The VM: a set of domains run round-robin; messaging between them.
pub struct Nodule {
    pub domains: Vec<Domain>,
    pub steps: u64,
    pub max_steps: u64,
}

impl Nodule {
    pub fn new(max_steps: u64) -> Self { Nodule { domains: Vec::new(), steps: 0, max_steps } }

    /// Spawn a program (already compiled to `Instr`) as a new domain. Returns its id.
    pub fn spawn(&mut self, name: &str, policy: GcPolicy, nlocals: u16, program: Vec<Instr>) -> usize {
        let d = Domain {
            name: name.to_string(), heap: Heap::new(), policy, program, pc: 0,
            stack: Vec::new(), locals: alloc::vec![V::Int(0); nlocals as usize], mailbox: Vec::new(),
            out: Vec::new(), state: DState::Ready,
        };
        self.domains.push(d);
        self.domains.len() - 1
    }

    /// Deliver a message to a domain's mailbox.
    pub fn send(&mut self, to: usize, v: V) { if let Some(d) = self.domains.get_mut(to) { d.mailbox.push(v); } }

    /// Run all domains round-robin until every domain is Done (or step budget hit).
    pub fn run(&mut self) -> Result<(), NoduleError> {
        loop {
            let mut all_done = true;
            for i in 0..self.domains.len() {
                if matches!(self.domains[i].state, DState::Done) { continue; }
                all_done = false;
                self.run_domain(i)?;
            }
            if all_done { return Ok(()); }
            if self.steps >= self.max_steps { return Ok(()); } // budget: stop quietly
        }
    }

    /// Execute one domain until it blocks (Recv on empty), completes, or exhausts a
    /// small slice (so the round-robin interleaves).
    fn run_domain(&mut self, id: usize) -> Result<(), NoduleError> {
        let mut slice = 0;
        loop {
            if self.steps >= self.max_steps { return Ok(()); }
            self.steps += 1;
            slice += 1;
            let d = &mut self.domains[id];
            if matches!(d.state, DState::Done) { return Ok(()); }
            if d.state == DState::Blocked { return Ok(()); }
            let ins = match d.program.get(d.pc).cloned() {
                Some(x) => x,
                None => { d.state = DState::Done; return Ok(()); }
            };
            d.pc += 1;
            match ins {
                Instr::PushInt(v) => d.stack.push(V::Int(v)),
                Instr::PushBool(b) => d.stack.push(V::Bool(b)),
                Instr::PushStr(s) => d.stack.push(V::Str(s)),
                Instr::Alloc(tag, n) => {
                    let mut kids = Vec::new();
                    for _ in 0..n { if let Some(V::Obj(h)) = d.stack.pop() { kids.push(h); } }
                    let h = d.heap.alloc(tag, kids);
                    d.stack.push(V::Obj(h));
                }
                Instr::Pop => { let _ = d.stack.pop(); }
                Instr::Stash(slot) => { let v = d.stack.last().cloned().ok_or(NoduleError::Underflow)?; if (slot as usize) < d.locals.len() { d.locals[slot as usize] = v; } }
                Instr::Load(slot) => { let v = d.locals.get(slot as usize).cloned().unwrap_or(V::Int(0)); d.stack.push(v); }
                Instr::HeapCount => { let c = d.heap.live_count() as i64; d.stack.push(V::Int(c)); }
                Instr::Collect => {
                    let roots: Vec<Handle> = d.stack.iter().filter_map(|v| if let V::Obj(h) = v { Some(*h) } else { None }).collect();
                    d.heap.mark_sweep(&roots);
                }
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                    let b = d.stack.pop().ok_or(NoduleError::Underflow)?.as_int()?;
                    let a = d.stack.pop().ok_or(NoduleError::Underflow)?.as_int()?;
                    let r = match ins {
                        Instr::Add => a.wrapping_add(b), Instr::Sub => a.wrapping_sub(b), Instr::Mul => a.wrapping_mul(b),
                        Instr::Div => { if b == 0 { return Err(NoduleError::Type("div0".into())); } a / b }
                        _ => { if b == 0 { return Err(NoduleError::Type("mod0".into())); } a % b }
                    };
                    d.stack.push(V::Int(r));
                }
                Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                    let b = d.stack.pop().ok_or(NoduleError::Underflow)?.as_int()?;
                    let a = d.stack.pop().ok_or(NoduleError::Underflow)?.as_int()?;
                    let r = match ins { Instr::Eq => a == b, Instr::Ne => a != b, Instr::Lt => a < b, Instr::Gt => a > b, Instr::Le => a <= b, _ => a >= b };
                    d.stack.push(V::Bool(r));
                }
                Instr::Neg => { let a = d.stack.pop().ok_or(NoduleError::Underflow)?.as_int()?; d.stack.push(V::Int(-a)); }
                Instr::Jmp(t) => d.pc = t as usize,
                Instr::Jz(t) => { let c = d.stack.pop().ok_or(NoduleError::Underflow)?; if !c.truthy() { d.pc = t as usize; } }
                Instr::Send(to) => {
                    let v = d.stack.pop().ok_or(NoduleError::Underflow)?;
                    if let Some(t) = self.domains.get_mut(to as usize) { t.mailbox.push(v); if t.state == DState::Blocked { t.state = DState::Ready; } }
                }
                Instr::Recv => {
                    if let Some(v) = d.mailbox.pop() { d.stack.push(v); }
                    else { d.pc -= 1; d.state = DState::Blocked; return Ok(()); }
                }
                Instr::Print => { let v = d.stack.pop().ok_or(NoduleError::Underflow)?; d.out.push(v.display()); }
                Instr::Halt => { d.state = DState::Done; return Ok(()); }
            }
            if slice >= 64 { return Ok(()); } // yield to keep scheduling fair
        }
    }

    /// Collect all domains' printed output, in domain order.
    pub fn all_output(&self) -> Vec<String> {
        let mut o = Vec::new();
        for d in &self.domains { o.extend(d.out.iter().cloned()); }
        o
    }
}

// ======================= language frontends =======================
// Three DISTINCT surfaces compiling to the SAME `Instr` core and running on the
// SAME Vm. Each is a mini frontend; the point demonstrated is the *shared runtime*,
// not the (deliberately shallow) dialects.

mod mini {
    use super::Instr;
    use alloc::format;
use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    #[derive(Clone, Debug, PartialEq)]
    enum Tk { Int(i64), Str(String), Id(String), K(String), Op(String) }

    fn lex(src: &str) -> Vec<Tk> {
        let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_whitespace() { i += 1; continue; }
            if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
            if c.is_ascii_digit() { let s=i; while i<b.len()&&b[i].is_ascii_digit(){i+=1;} o.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().unwrap())); continue; }
            if c == b'"' { i+=1; let s=i; while i<b.len()&&b[i]!=b'"'{i+=1;} o.push(Tk::Str(core::str::from_utf8(&b[s..i]).unwrap().to_string())); i+=1; continue; }
            if c.is_ascii_alphabetic() || c == b'_' { let s=i; while i<b.len()&&(b[i].is_ascii_alphanumeric()||b[i]==b'_'){i+=1;} o.push(Tk::Id(core::str::from_utf8(&b[s..i]).unwrap().to_string())); continue; }
            match c {
                b'+' => { o.push(Tk::Op("+".into())); i+=1; }
                b'-' => { o.push(Tk::Op("-".into())); i+=1; }
                b'*' => { o.push(Tk::Op("*".into())); i+=1; }
                b'/' => { o.push(Tk::Op("/".into())); i+=1; }
                b'%' => { o.push(Tk::Op("%".into())); i+=1; }
                b'(' => { o.push(Tk::Op("(".into())); i+=1; }
                b')' => { o.push(Tk::Op(")".into())); i+=1; }
                b'{' => { o.push(Tk::Op("{".into())); i+=1; }
                b'}' => { o.push(Tk::Op("}".into())); i+=1; }
                b';' => { o.push(Tk::Op(";".into())); i+=1; }
                b',' => { o.push(Tk::Op(",".into())); i+=1; }
                b'=' => { o.push(Tk::Op("=".into())); i+=1; }
                _ => { i+=1; }
            }
        }
        o
    }

    /// Dialect: which keyword spells "print". (Frontends differ in surface keywords.)
    pub struct Dialect { pub print_kw: &'static str }

    /// A tiny statement/expression compiler shared shape; each frontend supplies its
    /// dialect. Supports: `print(<expr>)`, `let/var/val x = <expr>`, `send <expr> to <id>`,
    /// `recv x`, integer arithmetic. (Deliberately minimal — the runtime is the point.)
    pub fn compile(src: &str, d: &Dialect) -> Result<(u16, Vec<Instr>), String> {
        let toks = lex(src);
        let mut p = 0usize;
        let mut code: Vec<Instr> = Vec::new();
        let mut nlocals = 0u16;
        // simple locals via a map to stack slots; we use a slot per declared name.
        let mut slots: Vec<(String, u16)> = Vec::new();
        let mut peek = |p: usize| toks.get(p);
        while p < toks.len() {
            match peek(p) {
                Some(Tk::Id(w)) if w == d.print_kw || w == "print" => {
                    p += 1;
                    // expect '(' expr ')'
                    if matches!(peek(p), Some(Tk::Op(o)) if o == "(") { p += 1; }
                    p = expr(&toks, p, &mut code, &slots);
                    if matches!(peek(p), Some(Tk::Op(o)) if o == ")") { p += 1; }
                    code.push(Instr::Print);
                }
                Some(Tk::Id(w)) if w == "let" || w == "var" || w == "val" => {
                    p += 1;
                    let name = match peek(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("name expected".into()) };
                    if matches!(peek(p), Some(Tk::Op(o)) if o == "=") { p += 1; }
                    p = expr(&toks, p, &mut code, &slots);
                    let slot = nlocals; nlocals += 1;
                    slots.push((name, slot));
                    code.push(Instr::Stash(slot));
                }
                Some(Tk::Id(w)) if w == "send" => {
                    p += 1;
                    p = expr(&toks, p, &mut code, &slots);
                    // `to N`
                    if let Some(Tk::Id(k)) = peek(p) { if k == "to" { p += 1; } }
                    let to = match peek(p) { Some(Tk::Int(n)) => { p += 1; *n as u32 }, _ => 0 };
                    code.push(Instr::Send(to));
                }
                Some(Tk::Id(w)) if w == "recv" => {
                    p += 1;
                    let name = match peek(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("recv name".into()) };
                    code.push(Instr::Recv);
                    let slot = nlocals; nlocals += 1;
                    slots.push((name, slot));
                    code.push(Instr::Stash(slot));
                }
                _ => { p += 1; }
            }
        }
        code.push(Instr::Halt);
        let _ = slots;
        Ok((nlocals, code))
    }

    /// Parse an expression into `code`, returning the new token position. Identifiers
    /// resolve to their declared slot via a linear reload (`Stash` model uses slots as
    /// locals; Load pushes them). We keep it simple: only ints/strings and + - * / ( ).
    fn expr(toks: &[Tk], mut p: usize, code: &mut Vec<Instr>, slots: &[(String,u16)]) -> usize {
        p = term(toks, p, code, slots);
        while let Some(Tk::Op(o)) = toks.get(p) {
            let ins = match o.as_str() { "+" => Instr::Add, "-" => Instr::Sub, _ => break };
            p += 1; p = term(toks, p, code, slots); code.push(ins);
        }
        p
    }
    fn term(toks: &[Tk], mut p: usize, code: &mut Vec<Instr>, slots: &[(String,u16)]) -> usize {
        p = factor(toks, p, code, slots);
        while let Some(Tk::Op(o)) = toks.get(p) {
            let ins = match o.as_str() { "*" => Instr::Mul, "/" => Instr::Div, "%" => Instr::Mod, _ => break };
            p += 1; p = factor(toks, p, code, slots); code.push(ins);
        }
        p
    }
    fn factor(toks: &[Tk], p: usize, code: &mut Vec<Instr>, slots: &[(String,u16)]) -> usize {
        match toks.get(p) {
            Some(Tk::Int(v)) => { code.push(Instr::PushInt(*v)); p + 1 }
            Some(Tk::Str(s)) => { code.push(Instr::PushStr(s.clone())); p + 1 }
            Some(Tk::Op(o)) if o == "(" => { let p2 = expr(toks, p + 1, code, slots); if matches!(toks.get(p2), Some(Tk::Op(x)) if x==")") { p2 + 1 } else { p2 } }
            Some(Tk::Op(o)) if o == "-" => { let p2 = factor(toks, p + 1, code, slots); code.push(Instr::Neg); p2 }
            Some(Tk::Id(n)) => { match slots.iter().rev().find(|(x,_)| x==n) { Some((_,s)) => code.push(Instr::Load(*s)), None => code.push(Instr::PushInt(0)) } p + 1 }
            _ => { code.push(Instr::PushInt(0)); p + 1 }
        }
    }
}

/// Go-like surface: `func`/`:=`-ish; prints via `print`.
pub fn compile_golike(src: &str) -> Result<(u16, Vec<Instr>), String> {
    mini::compile(src, &mini::Dialect { print_kw: "print" })
}
/// Kotlin-like surface: prints via `println`.
pub fn compile_kotlinlike(src: &str) -> Result<(u16, Vec<Instr>), String> {
    mini::compile(src, &mini::Dialect { print_kw: "println" })
}
/// Dart-like surface: prints via `write`.
pub fn compile_dartlike(src: &str) -> Result<(u16, Vec<Instr>), String> {
    mini::compile(src, &mini::Dialect { print_kw: "write" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn one_program_runs() {
        let (n, code) = compile_golike("print(1 + 2 * 3)").unwrap();
        let mut vm = Nodule::new(100_000);
        vm.spawn("g", GcPolicy::MarkSweep, n, code);
        vm.run().unwrap();
        assert_eq!(vm.domains[0].out, vec!["7".to_string()]);
    }

    #[test]
    fn three_languages_share_one_vm() {
        let (n1, c1) = compile_golike("print(6 * 7)").unwrap();      // 42
        let (n2, c2) = compile_kotlinlike("println(10 - 3)").unwrap(); // 7
        let (n3, c3) = compile_dartlike("write(2 + 2)").unwrap();      // 4
        let mut vm = Nodule::new(100_000);
        vm.spawn("go", GcPolicy::MarkSweep, n1, c1);
        vm.spawn("kt", GcPolicy::RefcountCycle, n2, c2);
        vm.spawn("dart", GcPolicy::Generational, n3, c3);
        vm.run().unwrap();
        let all = vm.all_output();
        assert!(all.contains(&"42".to_string()) && all.contains(&"7".to_string()) && all.contains(&"4".to_string()));
    }

    #[test]
    fn cross_domain_message_passing() {
        // domain 1 (Kotlin-like) sends 41 to domain 0 (Go-like); domain 0 recvs, +1, prints.
        let (n0, c0) = compile_golike("recv got\nprint(got + 1)").unwrap();
        let (n1, c1) = compile_kotlinlike("send 41 to 0\nprintln(0)").unwrap();
        let mut vm = Nodule::new(100_000);
        vm.spawn("go", GcPolicy::MarkSweep, n0, c0);
        vm.spawn("kt", GcPolicy::RefcountCycle, n1, c1);
        vm.run().unwrap_or_else(|e| panic!("run err {:?}", e));
        assert_eq!(vm.domains[0].out, vec!["42".to_string()], "cross-domain message computed 42");
    }

    #[test]
    fn per_domain_gc_isolated() {
        // domain A allocates objects then collects (roots empty) -> freed; domain B's
        // heap is a separate object, untouched.
        let mut vm = Nodule::new(1000);
        // A allocates two objects, then pops them (GcRoots empty), collect -> 0.
        let code_a = vec![Instr::Alloc(1, 0), Instr::Alloc(1, 0),
                          Instr::Pop, Instr::Pop, Instr::Collect, Instr::HeapCount, Instr::Print, Instr::Halt];
        let code_b = vec![Instr::PushInt(9), Instr::Alloc(1, 0), Instr::HeapCount, Instr::Print, Instr::Halt];
        let a = vm.spawn("a", GcPolicy::MarkSweep, 0, code_a);
        let b = vm.spawn("b", GcPolicy::MarkSweep, 0, code_b);
        vm.run().unwrap();
        assert_eq!(vm.domains[a].out, vec!["0".to_string()], "domain A collected back to 0");
        assert_eq!(vm.domains[b].out, vec!["1".to_string()], "domain B untouched, 1 live");
    }
}
