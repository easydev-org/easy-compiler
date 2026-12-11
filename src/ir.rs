//! The EarthVm-side execution machinery: the shared `Instr` IR, its **interpreter**,
//! and the language frontends that compile to it. NONE of this is in Nodule: Nodule
//! is only runtime *services* (heaps/GC/mailbox). The interpreter here drives those
//! services — it is the *dev-mode* engine (EarthVm). AOT/release mode lowers the same
//! IR to native code (via `ssa_native`) and calls Nodule services directly.

use crate::managed::GcPolicy;
use crate::nodule::{Nodule, V};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The shared core IR every frontend compiles to. Interpreted by EarthVm (dev) or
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
    /// load local[base + idx] (idx popped from stack), push value; (base, len)
    LoadIdx(u16, u16),
    /// store value into local[base + idx]: stack [.., idx, value]; (base, len)
    StoreIdx(u16, u16),
    /// pop cap, allocate a heap-backed i64 vector, push its handle
    VecNew,
    /// stack [.., handle, value] -> push the (possibly grown) handle back; len grows
    VecPush,
    /// stack [.., handle] -> push its length
    VecLen,
    /// stack [.., handle, idx] -> push element
    VecGet,
    /// stack [.., handle, idx, value] -> store element (no push)
    VecSet,
    /// pop `n` values (in order) into a family-value list object, push its handle
    List(u32),
    /// pop `n` key,value pairs (in order) into a family-value dict, push its handle
    Dict(u32),
    /// stack [.., container, idx] -> push element (list/tuple/vec/str; dict by key)
    IndexGet,
    /// stack [.., container, idx, value] -> store element (no push); pushes value
    IndexSet,
    /// stack [.., container, start, end] -> push a sub-slice (list/tuple/str). Sentinels:
    /// start `i64::MIN` = omitted (0), end `i64::MAX` = omitted (len). Negative indices wrap.
    Slice,
    /// stack [.., dict, key, default] -> push dict[key] or default if absent
    DictGet,
    /// pop bytes ptr? No — heap string from a string literal already on stack is a
    /// separate path; these operate on heap-string handles.
    /// pop a Box<str> source operand: we encode via StrLit(handle) at compile time.
    /// stack [.., bytes-literal-idx] handled by StrPushLit; here: heap string ops.
    /// stack [.., handle] -> push byte length
    StrLen,
    /// stack [.., handle] -> push character (UTF-8 code point) count
    StrCharCount,
    /// stack [.., a, b] -> push new concatenated heap string handle
    StrConcat,
    /// stack [.., a, b] -> push lexicographic compare (-1/0/1)
    StrCmp,
    /// stack [.., a, b] -> push bool equality
    StrEq,
    /// push a fresh heap string built from an inline literal (pops nothing)
    StrLit(String),
    HeapCount,
    Collect,
    Add, Sub, Mul, Div, Mod,
    Eq, Ne, Lt, Gt, Le, Ge,
    Neg,
    And, Or, Not,
    /// duplicate top of stack
    Dup,
    Jmp(u32),
    Jz(u32),
    /// pop TOS; if it is non-zero (truthy) jump
    Jnz(u32),
    Send(u32),
    Recv,
    /// stack [.., value, to_domain] -> send value to domain `to_domain` (zero-copy
    /// reference for heap objects), pushing nothing. Domain-targeted (Opal `send`).
    SendDyn,
    /// call function `idx` with `argc` args (args on stack; result pushed on return)
    Call(u16, u8),
    /// return from a function with the top-of-stack as value
    Return,
    Print,
    Halt,
    /// create a lazy generator from function `idx` with `argc` args; push a task id (int)
    GenNew(u16, u8),
    /// drive the generator (task id on TOS): push (value, ok) — ok=1 if a value was
    /// produced, 0 at end.
    GenNext,
    /// suspend the current (generator) task, capturing TOS as the yielded value, and
    /// push a placeholder 0 (so the `yield` expression evaluates to something).
    Yield,
    /// spawn function `idx` (func index on TOS, then `argc` args) as a concurrent task;
    /// push its task id.
    Spawn(u8),
    /// await the task id on TOS: suspend until it finishes, then push its result.
    Await,
    /// generic language-level builtin: pops `argc` args, runs operation `b`, pushes result.
    CallB(B, u8),
}

/// Shared IR builtins (language-level operations the frontends lower to `Instr::CallB`).
/// They are implemented ONCE in the shared interpreter over `V`, so every frontend gets
/// identical semantics (and the private Opal VM is not needed for them). `CallB` pops
/// `argc` values; `b` selects the operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum B {
    // strings (argc: the receiver is the first popped arg)
    Upper, Lower, Strip,         // 1
    Split, Join, Find, StartsWith, EndsWith, Replace, // 2-3
    Format, // [fmt, args-list] -> formatted string
    // collections
    Keys, Values, Items, Sum, Sorted, Enumerate, Reversed, SetNew, Copy, TypeOf, Abs, Pop, // 1
    Min, Max, MinList, MaxList, Zip, SetAdd, SetUnion, SetIntersection, SetDifference, Count, Any, All, // 2
    Append, // 2: (list, value) -> in-place push, returns list
    IndexOf, // 2: (list, value) -> index or -1
    Replace3, // 3
    Range, // 2: (start, end) -> list
    Contains, // 2: (list, value) -> bool
    DictPop, // 2: (dict, key) -> value (removes), or 3: (dict,key,default)
    DictUpdate, // 2: (dict, other) -> dict
    SetDefault, // 3: (dict, key, default) -> value
    // Result<T,E> — the family error channel (no exceptions)
    OkNew, ErrNew, // 1
    Unwrap, UnwrapErr, IsOk, IsErr, OkVal, ErrVal, UnwrapOr, // 1-2
    Expect, // 2: (result, msg)
    MapOk, MapErr, AndThen, // 2
    Str, // 1: stringify a value (Opal `str(x)`)
    ToTuple, // 1: retag a list as a tuple (distinct kind)
    Pow, FloorDiv, // 2: integer ** and // (Python semantics)
    ListIndexStrict, // 2: list.index(x) -> index or Err
    Range1, // 1: range(n) -> [0..n)
    // network host builtins (via Interp.host; None => Err/-1)
    NetConnect, NetClose, NetRecvLine, NetTryRecv, // 1
    NetSend, // 2
}

/// A compiled program: a set of functions (index 0 = entry/main) + a name->index map.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub funcs: Vec<Func>,
}
#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub nparams: u8,
    pub nlocals: u16,
    pub code: Vec<Instr>,
}
impl Program {
    pub fn find(&self, name: &str) -> Option<u16> { self.funcs.iter().position(|f| f.name == name).map(|i| i as u16) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExecError { Type(String), Underflow, Domain(String) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum DState { Ready, Blocked, Done }

/// A domain's *execution* state (program + stack + pc), on top of Nodule's resources.
struct Frame { func: u16, pc: usize, base: usize }
struct Exec {
    prog: u32,                 // index into Interp.progs
    frames: Vec<Frame>,
    stack: Vec<V>,
    state: DState,
    dom: usize,
    /// cooperative task state (generators + async). `gen` marks a generator task;
    /// `yielded` holds the value produced by the last `Yield`; `done` marks a task that
    /// has finished and whose result sits on top of `stack`.
    gen: bool,
    yielded: Option<V>,
    done: bool,
    /// for `Await`: the task id we are blocked on (resume when it finishes).
    waiting_on: Option<usize>,
}

/// EarthVm's interpreter over a set of Nodule domains.
pub struct Interp {
    pub rt: Nodule,
    execs: Vec<Exec>,
    progs: Vec<Program>,
    steps: u64,
    max_steps: u64,
    /// Optional host services for network builtins (Opal `net_*`). `None` = no network
    /// (the calls return Err results / -1). This replaces the private VM's `Host`.
    pub host: Option<alloc::boxed::Box<dyn crate::opal::Host>>,
}

impl Interp {
    pub fn new(max_steps: u64) -> Self { Interp { rt: Nodule::new(), execs: Vec::new(), progs: Vec::new(), steps: 0, max_steps, host: None } }
    /// Attach host services (network) for `net_*` builtins.
    pub fn with_host(mut self, h: alloc::boxed::Box<dyn crate::opal::Host>) -> Self { self.host = Some(h); self }

    pub fn count(&self) -> usize { self.execs.len() }
    /// The Nodule domain id backing exec/domain `i`.
    pub fn domain_of(&self, i: usize) -> usize { self.execs[i].dom }
    /// Clone the program running in exec `i` (for JIT/AOT codegen by a host like EarthVm).
    pub fn program_of(&self, i: usize) -> Program { self.progs[self.execs[i].prog as usize].clone() }
    /// Mark exec `i` finished (e.g. it already ran via native code), so `run` skips it.
    pub fn mark_done(&mut self, i: usize) { self.execs[i].state = DState::Done; }
    /// Is exec `i` already finished?
    pub fn is_done(&self, i: usize) -> bool { matches!(self.execs[i].state, DState::Done) }
    pub fn domain_name(&self, i: usize) -> String { self.rt.domains[self.execs[i].dom].name.clone() }
    pub fn output(&self, i: usize) -> Vec<String> { self.rt.output(self.execs[i].dom) }
    pub fn all_output(&self) -> Vec<String> { self.rt.all_output() }
    pub fn policy(&self, i: usize) -> Option<GcPolicy> { self.rt.policy(self.execs[i].dom) }
    pub fn stack_last(&self, i: usize) -> Option<&V> { self.execs[i].stack.last() }

    /// Spawn a single-function program (legacy convenience -> a Program with one func).
    pub fn spawn(&mut self, name: &str, policy: GcPolicy, nlocals: u16, code: Vec<Instr>) -> usize {
        let prog = Program { funcs: alloc::vec![Func { name: "main".into(), nparams: 0, nlocals, code }] };
        self.spawn_program(name, policy, prog)
    }

    /// Spawn a multi-function program; entry is func 0.
    pub fn spawn_program(&mut self, name: &str, policy: GcPolicy, prog: Program) -> usize {
        let dom = self.rt.spawn(name, policy);
        self.spawn_program_on(dom, prog)
    }

    /// Run a whole [`Program`] to completion on a fresh domain and return its printed
    /// output. This is the **single canonical interpreter entry** used by every language
    /// that lowers to the shared IR (the unified execution path).
    pub fn run_program(name: &str, policy: GcPolicy, prog: Program) -> Result<Vec<String>, ExecError> {
        let mut it = Interp::new(10_000_000);
        let id = it.spawn_program(name, policy, prog);
        it.run()?;
        Ok(it.output(id))
    }

    /// Spawn a program onto an EXISTING domain id (shared runtime; used when a host like
    /// EarthVm already created the domain, e.g. for a script language on the shared Nodule).
    pub fn spawn_program_on(&mut self, dom: usize, prog: Program) -> usize {
        let pi = self.progs.len() as u32;
        let nlocals = prog.funcs[0].nlocals as usize;
        self.progs.push(prog);
        let mut stack = Vec::with_capacity(nlocals);
        for _ in 0..nlocals { stack.push(V::Int(0)); }
        self.execs.push(Exec { prog: pi, frames: alloc::vec![Frame { func: 0, pc: 0, base: 0 }], stack, state: DState::Ready, dom, gen: false, yielded: None, done: false, waiting_on: None });
        self.execs.len() - 1
    }

    pub fn send(&mut self, to: usize, v: V) { let dom = self.execs[to].dom; self.rt.send(dom, v); }

    pub fn run(&mut self) -> Result<(), ExecError> {
        loop {
            let mut all_done = true;
            for i in 0..self.execs.len() {
                if matches!(self.execs[i].state, DState::Done) { continue; }
                // generator tasks are lazy: they advance only when driven by GenNext, and an
                // un-exhausted generator must not block program completion.
                if self.execs[i].gen { continue; }
                all_done = false;
                // a blocked task waiting on another: if that one finished, unblock.
                if self.execs[i].state == DState::Blocked {
                    if let Some(t) = self.execs[i].waiting_on {
                        if self.execs.get(t).map(|e| e.done).unwrap_or(true) {
                            self.execs[i].state = DState::Ready;
                            self.execs[i].waiting_on = None;
                        }
                    }
                    if self.execs[i].state == DState::Blocked { continue; }
                }
                // generator tasks only advance when driven by GenNext (skip here).
                if self.execs[i].gen { continue; }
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
            if matches!(self.execs[id].state, DState::Done) { return Ok(()); }
            if self.execs[id].state == DState::Blocked { return Ok(()); }
            let pi = self.execs[id].prog as usize;
            let (func_idx, pc) = match self.execs[id].frames.last() { Some(f) => (f.func, f.pc), None => { self.execs[id].state = DState::Done; return Ok(()); } };
            let ins = match self.progs[pi].funcs[func_idx as usize].code.get(pc).cloned() {
                Some(x) => x,
                None => { // fell off end -> return 0
                    self.do_return(id, V::Int(0)); continue; }
            };
            self.execs[id].frames.last_mut().unwrap().pc = pc + 1;
            match ins {
                Instr::PushInt(v) => self.execs[id].stack.push(V::Int(v)),
                Instr::PushBool(b) => self.execs[id].stack.push(V::Bool(b)),
                Instr::PushStr(s) => self.execs[id].stack.push(V::Str(s)),
                Instr::Alloc(tag, n) => {
                    let mut kids = Vec::new();
                    for _ in 0..n { if let Some(V::Obj(h)) = self.execs[id].stack.pop() { kids.push(h); } }
                    let dom = self.execs[id].dom;
                    let h = self.rt.alloc(dom, tag, kids).ok_or_else(|| ExecError::Domain("alloc".into()))?;
                    self.execs[id].stack.push(V::Obj(h));
                }
                Instr::Pop => { let _ = self.execs[id].stack.pop(); }
                Instr::Stash(slot) => { let v = self.execs[id].stack.last().cloned().ok_or(ExecError::Underflow)?; let base = self.execs[id].frames.last().unwrap().base; let idx = base + slot as usize; if idx < self.execs[id].stack.len() { self.execs[id].stack[idx] = v; } }
                Instr::Load(slot) => { let base = self.execs[id].frames.last().unwrap().base; let v = self.execs[id].stack.get(base + slot as usize).cloned().unwrap_or(V::Int(0)); self.execs[id].stack.push(v); }
                Instr::LoadIdx(slot, len) => { let i = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()?; if i < 0 || i as usize >= len as usize { return Err(ExecError::Type("array index out of bounds".into())); } let base = self.execs[id].frames.last().unwrap().base; let v = self.execs[id].stack.get(base + slot as usize + i as usize).cloned().unwrap_or(V::Int(0)); self.execs[id].stack.push(v); }
                Instr::StoreIdx(slot, len) => { let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let i = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()?; if i < 0 || i as usize >= len as usize { return Err(ExecError::Type("array index out of bounds".into())); } let base = self.execs[id].frames.last().unwrap().base; let idx = base + slot as usize + i as usize; if idx < self.execs[id].stack.len() { self.execs[id].stack[idx] = v; } }
                Instr::VecNew => { let cap = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()?; let dom = self.execs[id].dom; let h = self.rt.vec_new(dom, cap.max(0) as usize).ok_or_else(|| ExecError::Domain("vec_new".into()))?; self.execs[id].stack.push(V::Obj(h)); }
                Instr::VecPush => { let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let hv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let owned = self.cow(dom, &hv); match self.own(dom, &owned) { Some((od, h)) => { let val = v.as_int()?; self.rt.vec_push(od, h, val); self.execs[id].stack.push(V::Obj(h)); }, None => self.execs[id].stack.push(owned) } }
                Instr::VecLen => { let hv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let n = match self.own(dom, &hv) { Some((od, h)) => {
                    match self.rt.obj_tag(od, h) {
                        Some(t) if t == crate::nodule::STR_TAG => self.rt.str_char_count(od, h),
                        Some(t) if t == crate::managed::tags::LIST || t == crate::managed::tags::TUPLE || t == crate::managed::tags::DICT => {
                            let d = self.rt.obj_data(od, h).map(|x| x.to_vec()).unwrap_or_default();
                            if d.len() >= 4 { u32::from_le_bytes(d[0..4].try_into().unwrap()) as i64 / if t == crate::managed::tags::DICT { 2 } else { 1 } } else { 0 }
                        }
                        _ => self.rt.vec_len(od, h),
                    }
                }, None => 0 }; self.execs[id].stack.push(V::Int(n)); }
                Instr::VecGet => { let iv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let hv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let i = iv.as_int()?; match self.own(dom, &hv) { Some((od, h)) => { let v = self.rt.vec_get(od, h, i); self.execs[id].stack.push(V::Int(v)); }, None => self.execs[id].stack.push(V::Int(0)) } }
                Instr::VecSet => { let vv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let iv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let hv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let v = vv.as_int()?; let i = iv.as_int()?; let owned = self.cow(dom, &hv); if let Some((od, h)) = self.own(dom, &owned) { self.rt.vec_set(od, h, i, v); } }
                Instr::List(n) => {
                    let dom = self.execs[id].dom;
                    let mut items = Vec::with_capacity(n as usize);
                    for _ in 0..n { let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; items.push(v); }
                    items.reverse();
                    let items: Vec<V> = items.into_iter().map(|v| self.to_local(dom, v)).collect();
                    let data = crate::caps::encode_seq(&items.iter().map(v_to_wire).collect::<Vec<_>>());
                    let kids: Vec<crate::managed::Handle> = items.iter().filter_map(|v| if let V::Obj(h) = v { Some(*h) } else { None }).collect();
                    let h = self.rt.heap_alloc(dom, crate::managed::tags::LIST, kids.clone()).ok_or_else(|| ExecError::Domain("list alloc".into()))?;
                    self.rt.set_obj(dom, h, data, kids);
                    self.execs[id].stack.push(V::Obj(h));
                }
                Instr::Dict(n) => {
                    let dom = self.execs[id].dom;
                    let mut pairs: Vec<(V, V)> = Vec::with_capacity(n as usize);
                    for _ in 0..n { let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let k = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; pairs.push((k, v)); }
                    pairs.reverse();
                    let pairs: Vec<(V, V)> = pairs.into_iter().map(|(k, v)| (self.to_local(dom, k), self.to_local(dom, v))).collect();
                    let wire: Vec<(crate::caps::WireVal, crate::caps::WireVal)> = pairs.iter().map(|(k, v)| (v_to_wire(k), v_to_wire(v))).collect();
                    let data = crate::caps::encode_map(&wire);
                    let kids: Vec<crate::managed::Handle> = pairs.iter().flat_map(|(k, v)| [k, v]).filter_map(|v| if let V::Obj(h) = v { Some(*h) } else { None }).collect();
                    let h = self.rt.heap_alloc(dom, crate::managed::tags::DICT, kids.clone()).ok_or_else(|| ExecError::Domain("dict alloc".into()))?;
                    self.rt.set_obj(dom, h, data, kids);
                    self.execs[id].stack.push(V::Obj(h));
                }
                Instr::IndexGet => {
                    let iv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let cv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let dom = self.execs[id].dom;
                    let v = self.index_get(dom, &cv, &iv)?;
                    self.execs[id].stack.push(v);
                }
                Instr::IndexSet => {
                    let vv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let iv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let cv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let dom = self.execs[id].dom;
                    self.index_set(dom, &cv, &iv, &vv)?;
                    self.execs[id].stack.push(vv);
                }
                Instr::Slice => {
                    let endv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()?;
                    let startv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()?;
                    let cv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let dom = self.execs[id].dom;
                    let v = self.slice(dom, &cv, startv, endv)?;
                    self.execs[id].stack.push(v);
                }
                Instr::DictGet => {
                    let dflt = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let k = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let cv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let dom = self.execs[id].dom;
                    let v = match self.index_get(dom, &cv, &k) { Ok(v) => v, Err(_) => dflt };
                    self.execs[id].stack.push(v);
                }
                Instr::CallB(b, argc) => {
                    let mut args = Vec::with_capacity(argc as usize);
                    for _ in 0..argc { args.push(self.execs[id].stack.pop().ok_or(ExecError::Underflow)?); }
                    args.reverse();
                    let dom = self.execs[id].dom;
                    let r = self.call_builtin(dom, b, &args)?;
                    self.execs[id].stack.push(r);
                }
                Instr::Dup => { let v = self.execs[id].stack.last().cloned().ok_or(ExecError::Underflow)?; self.execs[id].stack.push(v); }
                Instr::Jnz(t) => { let c = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; if c.truthy() { self.execs[id].frames.last_mut().unwrap().pc = t as usize; } }
                Instr::StrLen => { let hv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let n = match &hv { V::Str(s) => s.len() as i64, _ => match self.own(dom, &hv) { Some((od, h)) => self.rt.str_len(od, h), None => 0 } }; self.execs[id].stack.push(V::Int(n)); }
                Instr::StrCharCount => { let hv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let n = match &hv { V::Str(s) => s.chars().count() as i64, _ => match self.own(dom, &hv) { Some((od, h)) => self.rt.str_char_count(od, h), None => 0 } }; self.execs[id].stack.push(V::Int(n)); }
                Instr::StrConcat => { let bv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let av = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let ab = self.as_bytes(dom, &av)?; let bb = self.as_bytes(dom, &bv)?; let mut all = ab; all.extend_from_slice(&bb); let h = self.rt.str_new(dom, &all).ok_or_else(|| ExecError::Domain("str_new".into()))?; self.execs[id].stack.push(V::Obj(h)); }
                Instr::StrCmp => { let bv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let av = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let a = self.as_bytes(dom, &av)?; let b = self.as_bytes(dom, &bv)?; let r = match a.cmp(&b) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }; self.execs[id].stack.push(V::Int(r)); }
                Instr::StrEq => { let bv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let av = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let r = self.as_bytes(dom, &av)? == self.as_bytes(dom, &bv)?; self.execs[id].stack.push(V::Bool(r)); }
                Instr::StrLit(sv) => { let dom = self.execs[id].dom; let h = self.rt.str_new(dom, sv.as_bytes()).ok_or_else(|| ExecError::Domain("str_new".into()))?; self.execs[id].stack.push(V::Obj(h)); }
                Instr::HeapCount => { let c = self.rt.live_count(self.execs[id].dom) as i64; self.execs[id].stack.push(V::Int(c)); }
                Instr::Collect => {
                    // Local Objs are roots of this domain; cross-domain Refs are pinned
                    // as exports of their owner heap (never traced into ours).
                    let dom = self.execs[id].dom;
                    let roots: Vec<crate::managed::Handle> = self.execs[id].stack.iter().filter_map(|v| if let V::Obj(h) = v { Some(*h) } else { None }).collect();
                    self.rt.collect(dom, &roots);
                }
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                    let bv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let av = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    // string concatenation: both operands heap strings
                    if let Instr::Add = ins {
                        let dom = self.execs[id].dom;
                        if self.is_str(dom, &av) && self.is_str(dom, &bv) {
                            let mut all = self.as_bytes(dom, &av)?; all.extend_from_slice(&self.as_bytes(dom, &bv)?);
                            let h = self.rt.str_new(dom, &all).ok_or_else(|| ExecError::Domain("str_new".into()))?;
                            self.execs[id].stack.push(V::Obj(h));
                            continue;
                        }
                    }
                    // string repetition: "ab" * n
                    if let Instr::Mul = ins {
                        let dom = self.execs[id].dom;
                        if self.is_str(dom, &av) {
                            let base = self.as_bytes(dom, &av)?; let n = bv.as_int().unwrap_or(0);
                            let mut all = Vec::new(); let mut i = 0; while i < n { all.extend_from_slice(&base); i += 1; }
                            let h = self.rt.str_new(dom, &all).ok_or_else(|| ExecError::Domain("str_new".into()))?;
                            self.execs[id].stack.push(V::Obj(h)); continue;
                        }
                        if self.is_str(dom, &bv) {
                            let base = self.as_bytes(dom, &bv)?; let n = av.as_int().unwrap_or(0);
                            let mut all = Vec::new(); let mut i = 0; while i < n { all.extend_from_slice(&base); i += 1; }
                            let h = self.rt.str_new(dom, &all).ok_or_else(|| ExecError::Domain("str_new".into()))?;
                            self.execs[id].stack.push(V::Obj(h)); continue;
                        }
                    }
                    // `"fmt" % args`: percent-format when the left operand is a string.
                    if let Instr::Mod = ins {
                        let dom = self.execs[id].dom;
                        if self.is_str(dom, &av) {
                            let fmt = self.str_of(dom, &av);
                            let is_seq = match self.own(dom, &bv) { Some((od, h)) => matches!(self.rt.obj_tag(od, h), Some(t) if t == crate::managed::tags::LIST || t == crate::managed::tags::TUPLE), None => false };
                            let items = if is_seq { self.as_list(dom, &bv) } else { alloc::vec![bv.clone()] };
                            let parts: Vec<alloc::string::String> = items.iter().map(|v| self.fmt_val(dom, v)).collect();
                            let out = simple_format(&fmt, &parts);
                            let h = self.rt.str_new(dom, out.as_bytes()).ok_or_else(|| ExecError::Domain("str_new".into()))?;
                            self.execs[id].stack.push(V::Obj(h));
                            continue;
                        }
                    }
                    let b = bv.as_int()?;
                    let a = av.as_int()?;
                    let r = match ins { Instr::Add => a.wrapping_add(b), Instr::Sub => a.wrapping_sub(b), Instr::Mul => a.wrapping_mul(b), Instr::Div => { if b==0 { return Err(ExecError::Type("div0".into())); } a/b }, _ => { if b==0 { return Err(ExecError::Type("mod0".into())); } a%b } };
                    self.execs[id].stack.push(V::Int(r));
                }
                Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                    let bv = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let av = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let dom = self.execs[id].dom;
                    if self.is_str(dom, &av) && self.is_str(dom, &bv) {
                        let a = self.as_bytes(dom, &av)?; let b = self.as_bytes(dom, &bv)?;
                        let ord = match a.cmp(&b) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 };
                        let r = match ins { Instr::Eq => ord == 0, Instr::Ne => ord != 0, Instr::Lt => ord < 0, Instr::Gt => ord > 0, Instr::Le => ord <= 0, _ => ord >= 0 };
                        self.execs[id].stack.push(V::Bool(r));
                        continue;
                    }
                    // structural equality for containers (Eq/Ne only)
                    if matches!(ins, Instr::Eq | Instr::Ne) && (self.own(dom, &av).is_some() || self.own(dom, &bv).is_some()) {
                        let eq = self.v_eq(dom, &av, &bv);
                        self.execs[id].stack.push(V::Bool(if matches!(ins, Instr::Eq) { eq } else { !eq }));
                        continue;
                    }
                    let b = bv.as_int()?;
                    let a = av.as_int()?;
                    let r = match ins { Instr::Eq => a==b, Instr::Ne => a!=b, Instr::Lt => a<b, Instr::Gt => a>b, Instr::Le => a<=b, _ => a>=b };
                    self.execs[id].stack.push(V::Bool(r));
                }
                Instr::Neg => { let a = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()?; self.execs[id].stack.push(V::Int(-a)); }
                Instr::Not => { let a = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; self.execs[id].stack.push(V::Bool(!a.truthy())); }
                Instr::And => { let b = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let a = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; self.execs[id].stack.push(V::Bool(a.truthy() && b.truthy())); }
                Instr::Or => { let b = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let a = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; self.execs[id].stack.push(V::Bool(a.truthy() || b.truthy())); }
                Instr::Jmp(t) => self.execs[id].frames.last_mut().unwrap().pc = t as usize,
                Instr::Jz(t) => { let c = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; if !c.truthy() { self.execs[id].frames.last_mut().unwrap().pc = t as usize; } }
                Instr::Send(to) => {
                    let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let from_dom = self.execs[id].dom;
                    let dom = self.execs[to as usize].dom;
                    // Cross-domain: heap objects pass as zero-copy references (the receiver
                    // reads them via the interop capability views); scalars by value.
                    self.rt.send_value(from_dom, dom, v);
                    if matches!(self.execs[to as usize].state, DState::Blocked) { self.execs[to as usize].state = DState::Ready; }
                }
                Instr::Recv => {
                    let dom = self.execs[id].dom;
                    if let Some(v) = self.rt.recv(dom) {
                        // Zero-copy: a cross-domain reference stays a `V::Ref` on the stack.
                        // Reads dispatch against the owner's heap via `own()`; only a
                        // mutation materializes it (`cow()`), so a plain read pays nothing.
                        self.execs[id].stack.push(v);
                    }
                    else { self.execs[id].frames.last_mut().unwrap().pc -= 1; self.execs[id].state = DState::Blocked; return Ok(()); }
                }
                Instr::SendDyn => {
                    let to = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()? as usize;
                    let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    let from_dom = self.execs[id].dom;
                    let to_dom = match self.execs.get(to) { Some(e) => e.dom, None => to };
                    self.rt.send_value(from_dom, to_dom, v);
                    if let Some(e) = self.execs.get_mut(to) { if matches!(e.state, DState::Blocked) { e.state = DState::Ready; } }
                    // `send(...)` is an expression returning 0 in Opal; keep the stack shape.
                    self.execs[id].stack.push(V::Int(0));
                }
                Instr::Call(fi, argc) => {
                    // args are on the stack; new frame locals occupy [base..base+nlocals)
                    let f = &self.progs[pi].funcs[fi as usize];
                    let base = self.execs[id].stack.len() - argc as usize;
                    // extend stack to hold all locals (args already occupy first argc slots)
                    let want = base + f.nlocals as usize;
                    while self.execs[id].stack.len() < want { self.execs[id].stack.push(V::Int(0)); }
                    self.execs[id].frames.push(Frame { func: fi, pc: 0, base });
                }
                Instr::Return => { let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; self.do_return(id, v); }
                Instr::Print => { let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?; let dom = self.execs[id].dom; let s = self.fmt_val(dom, &v); self.rt.emit(dom, s); }
                Instr::Halt => { self.execs[id].state = DState::Done; self.execs[id].done = true; return Ok(()); }
                Instr::GenNew(idx, argc) => {
                    // args on the stack (below); spawn a suspended generator task.
                    let mut args = Vec::new();
                    for _ in 0..argc { args.push(self.execs[id].stack.pop().ok_or(ExecError::Underflow)?); }
                    args.reverse();
                    let gid = self.spawn_task(id, idx as usize, args, true)?;
                    self.execs[id].stack.push(V::Int(gid as i64));
                }
                Instr::GenNext => {
                    let g = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()? as usize;
                    if g >= self.execs.len() { self.execs[id].stack.push(V::Int(0)); self.execs[id].stack.push(V::Int(0)); continue; }
                    // a generator that already has a pending yield hands it out now
                    if let Some(v) = self.execs[g].yielded.take() {
                        self.execs[id].stack.push(v); self.execs[id].stack.push(V::Int(1)); continue;
                    }
                    if self.execs[g].done {
                        self.execs[id].stack.push(V::Int(0)); self.execs[id].stack.push(V::Int(0)); continue;
                    }
                    // run the generator until it yields or finishes
                    self.execs[g].state = DState::Ready;
                    let saved = self.steps;
                    self.run_domain(g)?;
                    self.steps = saved;
                    if let Some(v) = self.execs[g].yielded.take() {
                        self.execs[id].stack.push(v); self.execs[id].stack.push(V::Int(1));
                    } else {
                        self.execs[id].stack.push(V::Int(0)); self.execs[id].stack.push(V::Int(0));
                    }
                }
                Instr::Yield => {
                    // capture the yielded value (top of stack), then suspend the generator.
                    // (Opal emits a `PushInt(0)` after Yield to occupy the expression slot on
                    // resume, matching the private VM.)
                    let v = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?;
                    self.execs[id].yielded = Some(v);
                    self.execs[id].state = DState::Blocked;
                    return Ok(());
                }
                Instr::Spawn(argc) => {
                    let idx = self.execs[id].stack.pop().ok_or(ExecError::Underflow)?.as_int()? as usize;
                    let mut args = Vec::new();
                    for _ in 0..argc { args.push(self.execs[id].stack.pop().ok_or(ExecError::Underflow)?); }
                    args.reverse();
                    let tid = self.spawn_task(id, idx, args, false)?;
                    self.execs[id].stack.push(V::Int(tid as i64));
                }
                Instr::Await => {
                    let t = self.execs[id].stack.last().cloned().ok_or(ExecError::Underflow)?.as_int()? as usize;
                    // if the target is already done, consume the handle and push its result
                    if self.execs.get(t).map(|e| e.done).unwrap_or(true) {
                        let _ = self.execs[id].stack.pop();
                        let v = self.execs.get(t).and_then(|e| e.stack.last().cloned()).unwrap_or(V::Int(0));
                        self.execs[id].stack.push(v);
                        continue;
                    }
                    // otherwise block (without consuming the handle) and let the scheduler
                    // resume us: re-execute this Await once `t` is done.
                    self.execs[id].waiting_on = Some(t);
                    self.execs[id].frames.last_mut().unwrap().pc -= 1;
                    self.execs[id].state = DState::Blocked;
                    return Ok(());
                }
            }
            if slice >= 64 { return Ok(()); }
        }
    }

    /// Resolve a value to its owning domain + handle WITHOUT copying. A local `Obj` is
    /// `(dom, h)`; a cross-domain `Ref` is `(owner_dom, h)` — the interop zero-copy path:
    /// reads dispatch against the owner's heap, no materialization into `dom`.
    fn own(&self, dom: usize, v: &V) -> Option<(usize, crate::managed::Handle)> {
        match v { V::Obj(h) => Some((dom, *h)), V::Ref(r) => Some((r.dom, r.handle)), _ => None }
    }

    /// Materialize a value into `dom` (copying a cross-domain `Ref`). Used when embedding
    /// a value into a domain-local container (list/dict), which must own its elements.
    fn to_local(&mut self, dom: usize, v: V) -> V {
        match v {
            V::Ref(r) => match self.rt.copy_obj(r.dom, dom, r.handle) { Some(nh) => V::Obj(nh), None => V::Int(0) },
            V::Str(s) => match self.rt.str_new(dom, s.as_bytes()) { Some(h) => V::Obj(h), None => V::Int(0) },
            other => other,
        }
    }

    /// Copy-on-write for a *mutation* target: a cross-domain `Ref` is materialized into
    /// `dom` once (deep copy) and thereafter used as a local `Obj`. Returns the value to
    /// keep on the stack (so repeated mutations don't re-copy).
    fn cow(&mut self, dom: usize, v: &V) -> V {
        match v {
            V::Ref(r) => match self.rt.copy_obj(r.dom, dom, r.handle) { Some(nh) => V::Obj(nh), None => v.clone() },
            other => other.clone(),
        }
    }

    /// Is this value a heap string (local or cross-domain reference)?
    fn is_str(&self, dom: usize, v: &V) -> bool {
        match v {
            V::Str(_) => true,
            _ => match self.own(dom, v) { Some((od, h)) => self.rt.obj_tag(od, h) == Some(crate::nodule::STR_TAG), None => false },
        }
    }

    /// Read the bytes of a string value (local heap string, inline `V::Str`, or a
    /// cross-domain reference read through its owner's heap).
    fn as_bytes(&self, dom: usize, v: &V) -> Result<Vec<u8>, ExecError> {
        match v {
            V::Str(s) => Ok(s.as_bytes().to_vec()),
            _ => match self.own(dom, v) { Some((od, h)) => Ok(self.rt.str_get(od, h)), None => Err(ExecError::Type("expected string".into())) },
        }
    }

    fn index_get(&mut self, dom: usize, cont: &V, idx: &V) -> Result<V, ExecError> {
        let (hdom, h) = self.own(dom, cont).ok_or_else(|| ExecError::Type("index of non-object".into()))?;
        let tag = self.rt.obj_tag(hdom, h).ok_or_else(|| ExecError::Type("dead object".into()))?;
        if tag == crate::managed::tags::LIST || tag == crate::managed::tags::TUPLE {
            let i = idx.as_int()?;
            let vals = self.list_vals(hdom, h);
            let n = vals.len() as i64;
            let k = if i < 0 { i + n } else { i };
            if k < 0 || k >= n { return Err(ExecError::Type("list index out of range".into())); }
            return Ok(vals[k as usize].clone());
        }
        if tag == crate::managed::tags::DICT {
            let vals = self.list_vals(hdom, h); // flat [k,v,k,v]
            let mut p = 0;
            while p + 1 < vals.len() {
                if self.v_eq(hdom, &vals[p], idx) { return Ok(vals[p + 1].clone()); }
                p += 2;
            }
            return Err(ExecError::Type("key not found".into()));
        }
        if tag == crate::nodule::VEC_TAG {
            let i = idx.as_int()?;
            return Ok(V::Int(self.rt.vec_get(hdom, h, i)));
        }
        if tag == crate::nodule::STR_TAG {
            let i = idx.as_int()?;
            let bytes = self.rt.str_get(hdom, h);
            let ch: Vec<char> = alloc::string::String::from_utf8_lossy(&bytes).chars().collect();
            let n = ch.len() as i64;
            let k = if i < 0 { i + n } else { i };
            if k < 0 || k >= n { return Err(ExecError::Type("string index out of range".into())); }
            let mut buf = [0u8; 4];
            let one = ch[k as usize].encode_utf8(&mut buf).as_bytes().to_vec();
            // a fresh substring is owned by the accessing domain.
            let nh = self.rt.str_new(dom, &one).ok_or_else(|| ExecError::Domain("str_new".into()))?;
            return Ok(V::Obj(nh));
        }
        Err(ExecError::Type("cannot index this value".into()))
    }

    /// Materialize a family list/tuple/dict as `Vec<V>` (dicts as flat [k,v,...]).
    fn list_vals(&self, dom: usize, h: crate::managed::Handle) -> Vec<V> {
        let data = match self.rt.obj_data(dom, h) { Some(d) => d.to_vec(), None => return Vec::new() };
        crate::caps::decode_seq(&data).into_iter().map(|w| wire_to_v(self, dom, w)).collect()
    }

    /// Content-aware equality (strings compare by bytes, heap handles by identity).
    fn v_eq(&self, dom: usize, a: &V, b: &V) -> bool {
        let oa = self.own(dom, a); let ob = self.own(dom, b);
        if let (Some((ad, ah)), Some((bd, bh))) = (oa, ob) {
            let as_ = self.rt.obj_tag(ad, ah) == Some(crate::nodule::STR_TAG);
            let bs = self.rt.obj_tag(bd, bh) == Some(crate::nodule::STR_TAG);
            if as_ && bs { return self.rt.str_get(ad, ah) == self.rt.str_get(bd, bh); }
            let is_seq = |t: Option<u32>| t == Some(crate::managed::tags::LIST) || t == Some(crate::managed::tags::TUPLE) || t == Some(crate::managed::tags::DICT);
            let ta = self.rt.obj_tag(ad, ah); let tb = self.rt.obj_tag(bd, bh);
            if !(is_seq(ta) && is_seq(tb)) { return ah == bh && ad == bd; }
            // Python distinction: a tuple never equals a list (even with equal elements).
            let is_dict = |t: Option<u32>| t == Some(crate::managed::tags::DICT);
            if is_dict(ta) != is_dict(tb) { return false; }
            let is_tup = |t: Option<u32>| t == Some(crate::managed::tags::TUPLE);
            if is_tup(ta) != is_tup(tb) { return false; }
            let xa = self.list_vals(ad, ah); let xb = self.list_vals(bd, bh);
            if xa.len() != xb.len() { return false; }
            return xa.iter().zip(xb.iter()).all(|(p, q)| self.v_eq(ad, p, q) || self.v_eq(bd, p, q));
        }
        if let (Some((ad, ah)), Some(s)) = (oa, match b { V::Str(s) => Some(s), _ => None }) {
            if self.rt.obj_tag(ad, ah) == Some(crate::nodule::STR_TAG) { return self.rt.str_get(ad, ah) == s.as_bytes(); }
        }
        if let (Some((bd, bh)), Some(s)) = (ob, match a { V::Str(s) => Some(s), _ => None }) {
            if self.rt.obj_tag(bd, bh) == Some(crate::nodule::STR_TAG) { return self.rt.str_get(bd, bh) == s.as_bytes(); }
        }
        v_equal(a, b)
    }

    /// Python-style `repr` of a value (used for print and inside containers):
    /// strings are quoted, bools are True/False, lists/tuples/dicts are structural.
    fn fmt_val(&self, dom: usize, v: &V) -> alloc::string::String { self.repr_v(dom, v, false) }

    /// `repr=false` renders a top-level string raw (Opal `print`), `repr=true` quotes it
    /// (elements inside containers).
    fn repr_v(&self, dom: usize, v: &V, quote_str: bool) -> alloc::string::String {
        match v {
            V::Int(i) => alloc::format!("{}", i),
            V::Bool(b) => (if *b { "True" } else { "False" }).to_string(),
            V::Str(s) => if quote_str { alloc::format!("\"{}\"", s) } else { s.clone() },
            V::Result { ok, payload } => alloc::format!("{}({})", if *ok { "Ok" } else { "Err" }, self.repr_v(dom, payload, true)),
            V::Ref(_) | V::Obj(_) => {
                let (hdom, h) = match self.own(dom, v) { Some(x) => x, None => return v.display() };
                match self.rt.obj_tag(hdom, h) {
                    Some(t) if t == crate::nodule::STR_TAG => {
                        let b = self.rt.str_get(hdom, h);
                        let s = alloc::string::String::from_utf8_lossy(&b).into_owned();
                        if quote_str { alloc::format!("\"{}\"", s) } else { s }
                    }
                    Some(t) if t == crate::managed::tags::LIST || t == crate::managed::tags::TUPLE => {
                        let vals = self.list_vals(hdom, h);
                        let parts: Vec<alloc::string::String> = vals.iter().map(|x| self.repr_v(hdom, x, true)).collect();
                        if t == crate::managed::tags::TUPLE { alloc::format!("({})", parts.join(", ")) } else { alloc::format!("[{}]", parts.join(", ")) }
                    }
                    Some(t) if t == crate::managed::tags::DICT => {
                        let vals = self.list_vals(hdom, h);
                        let mut parts = Vec::new();
                        let mut p = 0;
                        while p + 1 < vals.len() { parts.push(alloc::format!("{}: {}", self.repr_v(hdom, &vals[p], true), self.repr_v(hdom, &vals[p + 1], true))); p += 2; }
                        alloc::format!("{{{}}}", parts.join(", "))
                    }
                    _ => v.display(),
                }
            }
        }
    }

    fn index_set(&mut self, dom: usize, cont: &V, idx: &V, val: &V) -> Result<(), ExecError> {
        // copy-on-write: a cross-domain Ref is materialized into `dom` before mutating.
        let owned = self.cow(dom, cont);
        let (hdom, h) = self.own(dom, &owned).ok_or_else(|| ExecError::Type("index of non-object".into()))?;
        let tag = self.rt.obj_tag(hdom, h).ok_or_else(|| ExecError::Type("dead object".into()))?;
        if tag == crate::managed::tags::LIST || tag == crate::managed::tags::DICT {
            let mut vals = self.list_vals(hdom, h);
            if tag == crate::managed::tags::LIST {
                let i = idx.as_int()?;
                let n = vals.len() as i64;
                let k = if i < 0 { i + n } else { i };
                if k < 0 || k >= n { return Err(ExecError::Type("list index out of range".into())); }
                vals[k as usize] = val.clone();
            } else {
                let mut p = 0; let mut found = false;
                while p + 1 < vals.len() { if self.v_eq(hdom, &vals[p], idx) { vals[p + 1] = val.clone(); found = true; break; } p += 2; }
                if !found { vals.push(idx.clone()); vals.push(val.clone()); }
            }
            let data = crate::caps::encode_seq(&vals.iter().map(v_to_wire).collect::<Vec<_>>());
            let kids: Vec<crate::managed::Handle> = vals.iter().filter_map(|v| if let V::Obj(x) = v { Some(*x) } else { None }).collect();
            self.rt.set_obj(hdom, h, data, kids);
            return Ok(());
        }
        if tag == crate::nodule::VEC_TAG {
            self.rt.vec_set(hdom, h, idx.as_int()?, val.as_int()?);
            return Ok(());
        }
        Err(ExecError::Type("cannot assign into this value".into()))
    }

    /// Python-style slice `[start:end]` (step 1) of a list/tuple/string. Sentinels:
    /// start `i64::MIN` (omitted → 0), end `i64::MAX` (omitted → len); negatives wrap.
    fn slice(&mut self, dom: usize, cont: &V, start: i64, end: i64) -> Result<V, ExecError> {
        let (hdom, h) = self.own(dom, cont).ok_or_else(|| ExecError::Type("slice of non-object".into()))?;
        let tag = self.rt.obj_tag(hdom, h).ok_or_else(|| ExecError::Type("dead object".into()))?;
        let norm = |i: i64, n: i64, is_start: bool| -> i64 {
            if is_start && i == i64::MIN { return 0; }
            if !is_start && i == i64::MAX { return n; }
            let mut x = if i < 0 { i + n } else { i };
            if x < 0 { x = 0; } if x > n { x = n; }
            x
        };
        if tag == crate::managed::tags::LIST || tag == crate::managed::tags::TUPLE {
            let vals = self.list_vals(hdom, h);
            let n = vals.len() as i64;
            let (s, e) = (norm(start, n, true), norm(end, n, false));
            let sub: Vec<V> = if s >= e { Vec::new() } else { vals[s as usize..e as usize].to_vec() };
            Ok(self.mk_list_from(dom, sub))
        } else if tag == crate::nodule::STR_TAG {
            let bytes = self.rt.str_get(hdom, h);
            let ch: Vec<char> = alloc::string::String::from_utf8_lossy(&bytes).chars().collect();
            let n = ch.len() as i64;
            let (s, e) = (norm(start, n, true), norm(end, n, false));
            let sub: alloc::string::String = if s >= e { alloc::string::String::new() } else { ch[s as usize..e as usize].iter().collect() };
            let nh = self.rt.str_new(dom, sub.as_bytes()).ok_or_else(|| ExecError::Domain("str_new".into()))?;
            Ok(V::Obj(nh))
        } else {
            Err(ExecError::Type("cannot slice this value".into()))
        }
    }

    /// Build a family list from already-domain-local values.
    fn mk_list_from(&mut self, dom: usize, items: Vec<V>) -> V {
        // Localize first: inline V::Str (no handle) must become a heap object before the
        // wire encoding, otherwise it would be stored by-length (data corruption).
        let items: Vec<V> = items.into_iter().map(|v| self.to_local(dom, v)).collect();
        let data = crate::caps::encode_seq(&items.iter().map(v_to_wire).collect::<Vec<_>>());
        let kids: Vec<crate::managed::Handle> = items.iter().filter_map(|v| if let V::Obj(h) = v { Some(*h) } else { None }).collect();
        match self.rt.heap_alloc(dom, crate::managed::tags::LIST, kids.clone()) {
            Some(h) => { self.rt.set_obj(dom, h, data, kids); V::Obj(h) }
            None => V::Int(0),
        }
    }

    /// Materialize a list/tuple value as `Vec<V>` (reads through a cross-domain ref too).
    fn as_list(&self, dom: usize, v: &V) -> Vec<V> {
        match self.own(dom, v) {
            Some((od, h)) => {
                let tag = self.rt.obj_tag(od, h);
                if tag == Some(crate::managed::tags::DICT) {
                    // flat [k,v,k,v] — return as-is (caller knows the shape)
                    self.list_vals(od, h)
                } else { self.list_vals(od, h) }
            }
            None => Vec::new(),
        }
    }

    fn str_of(&self, dom: usize, v: &V) -> alloc::string::String {
        match v {
            V::Str(s) => s.clone(),
            _ => match self.own(dom, v) {
                Some((od, h)) => {
                    let b = self.rt.str_get(od, h);
                    alloc::string::String::from_utf8_lossy(&b).into_owned()
                }
                None => alloc::string::String::new(),
            },
        }
    }

    /// Implement `Instr::CallB` — one shared definition of the language builtins.
    fn call_builtin(&mut self, dom: usize, b: crate::ir::B, args: &[V]) -> Result<V, ExecError> {
        use crate::ir::B::*;
        let arg = |i: usize| -> &V { args.get(i).unwrap_or(&V::Int(0)) };
        let sarg = |this: &Self, i: usize| -> alloc::string::String { this.str_of(dom, arg(i)) };
        let iarg = |i: usize| -> i64 { arg(i).as_int().unwrap_or(0) };
        // count of truthy/equal helper
        macro_rules! eq { ($x:expr, $y:expr) => { self.v_eq(dom, $x, $y) } }
        match b {
            // ---- strings ----
            Upper => { let s = sarg(self, 0).to_uppercase(); Ok(self.mk_str_str(dom, s)) }
            Lower => { let s = sarg(self, 0).to_lowercase(); Ok(self.mk_str_str(dom, s)) }
            Strip => { let s = sarg(self, 0).trim().to_string(); Ok(self.mk_str_str(dom, s)) }
            Split => {
                let sv = sarg(self, 0); let sep = args.get(1).map(|_| sarg(self, 1)).unwrap_or_else(|| " ".to_string());
                let parts: Vec<V> = if sep.is_empty() {
                    sv.chars().map(|c| self.mk_str_str(dom, c.to_string())).collect()
                } else {
                    sv.split(sep.as_str()).map(|p| self.mk_str_str(dom, p.to_string())).collect()
                };
                Ok(self.mk_list_from(dom, parts))
            }
            Join => {
                let sep = sarg(self, 0); let items = self.as_list(dom, arg(1));
                let parts: Vec<alloc::string::String> = items.iter().map(|v| self.fmt_val(dom, v)).collect();
                Ok(self.mk_str_str(dom, parts.join(&sep)))
            }
            Find => { let sv = sarg(self, 0); let nd = sarg(self, 1); Ok(V::Int(sv.find(&nd).map(|b| sv[..b].chars().count() as i64).unwrap_or(-1))) }
            StartsWith => { Ok(V::Bool(sarg(self, 0).starts_with(&sarg(self, 1)))) }
            EndsWith => { Ok(V::Bool(sarg(self, 0).ends_with(&sarg(self, 1)))) }
            Replace => { let sv = sarg(self, 0); let old = sarg(self, 1); let new = sarg(self, 2); Ok(self.mk_str_str(dom, if old.is_empty() { sv } else { sv.replace(&old, &new) })) }
            Replace3 => { let sv = sarg(self, 0); let old = sarg(self, 1); let new = sarg(self, 2); Ok(self.mk_str_str(dom, if old.is_empty() { sv } else { sv.replace(&old, &new) })) }
            Format => {
                let fmt = sarg(self, 0);
                let items = self.as_list(dom, arg(1));
                let parts: Vec<alloc::string::String> = items.iter().map(|v| self.fmt_val(dom, v)).collect();
                Ok(self.mk_str_str(dom, simple_format(&fmt, &parts)))
            }
            // ---- collections ----
            Keys => { let flat = self.as_list(dom, arg(0)); let keys: Vec<V> = flat.chunks(2).filter(|c| c.len()==2).map(|c| c[0].clone()).collect(); Ok(self.mk_list_from(dom, keys)) }
            Values => { let flat = self.as_list(dom, arg(0)); let vals: Vec<V> = flat.chunks(2).filter(|c| c.len()==2).map(|c| c[1].clone()).collect(); Ok(self.mk_list_from(dom, vals)) }
            Items => { let flat = self.as_list(dom, arg(0)); let pairs: Vec<V> = flat.chunks(2).filter(|c| c.len()==2).map(|c| { let kv = alloc::vec![c[0].clone(), c[1].clone()]; self.mk_list_from(dom, kv) }).collect(); Ok(self.mk_list_from(dom, pairs)) }
            Sum => { let items = self.as_list(dom, arg(0)); let mut t: i64 = 0; for v in &items { t = t.wrapping_add(v.as_int().unwrap_or(0)); } Ok(V::Int(t)) }
            Sorted => { let mut items = self.as_list(dom, arg(0)); items.sort_by(|a, b| a.as_int().unwrap_or(0).cmp(&b.as_int().unwrap_or(0))); Ok(self.mk_list_from(dom, items)) }
            Enumerate => { let items = self.as_list(dom, arg(0)); let out: Vec<V> = items.into_iter().enumerate().map(|(i, v)| { let pair = alloc::vec![V::Int(i as i64), v]; self.mk_list_from(dom, pair) }).collect(); Ok(self.mk_list_from(dom, out)) }
            Zip => { let xs = self.as_list(dom, arg(0)); let ys = self.as_list(dom, arg(1)); let n = xs.len().min(ys.len()); let out: Vec<V> = (0..n).map(|i| self.mk_list_from(dom, alloc::vec![xs[i].clone(), ys[i].clone()])).collect(); Ok(self.mk_list_from(dom, out)) }
            Reversed => { let mut items = self.as_list(dom, arg(0)); items.reverse(); Ok(self.mk_list_from(dom, items)) }
            SetNew => { let items = self.as_list(dom, arg(0)); let mut out: Vec<V> = Vec::new(); for v in items { if !out.iter().any(|x| self.v_eq(dom, x, &v)) { out.push(v); } } Ok(self.mk_list_from(dom, out)) }
            SetAdd => {
                let set = arg(0).clone(); let mut items = self.as_list(dom, arg(0));
                if !items.iter().any(|x| self.v_eq(dom, x, arg(1))) {
                    items.push(arg(1).clone());
                    if let Some((od, h)) = self.own(dom, &set) { let data = crate::caps::encode_seq(&items.iter().map(v_to_wire).collect::<Vec<_>>()); let kids: Vec<crate::managed::Handle> = items.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect(); self.rt.set_obj(od, h, data, kids); }
                }
                Ok(set)
            }
            SetUnion | SetIntersection | SetDifference => {
                let a = self.as_list(dom, arg(0)); let bl = self.as_list(dom, arg(1));
                let mut out: Vec<V> = Vec::new();
                match b {
                    SetUnion => { for v in a.into_iter().chain(bl.into_iter()) { if !out.iter().any(|x| self.v_eq(dom, x, &v)) { out.push(v); } } }
                    SetIntersection => { for v in a { if bl.iter().any(|y| self.v_eq(dom, &v, y)) && !out.iter().any(|x| self.v_eq(dom, x, &v)) { out.push(v); } } }
                    _ => { for v in a { if !bl.iter().any(|y| self.v_eq(dom, &v, y)) && !out.iter().any(|x| self.v_eq(dom, x, &v)) { out.push(v); } } }
                }
                Ok(self.mk_list_from(dom, out))
            }
            Append => {
                let list = arg(0).clone(); let mut items = self.as_list(dom, arg(0));
                items.push(arg(1).clone());
                if let Some((od, h)) = self.own(dom, &list) { let data = crate::caps::encode_seq(&items.iter().map(v_to_wire).collect::<Vec<_>>()); let kids: Vec<crate::managed::Handle> = items.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect(); self.rt.set_obj(od, h, data, kids); }
                Ok(list)
            }
            Pop => {
                let list = arg(0).clone(); let mut items = self.as_list(dom, arg(0));
                let v = items.pop().unwrap_or(V::Int(0));
                if let Some((od, h)) = self.own(dom, &list) { let data = crate::caps::encode_seq(&items.iter().map(v_to_wire).collect::<Vec<_>>()); let kids: Vec<crate::managed::Handle> = items.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect(); self.rt.set_obj(od, h, data, kids); }
                Ok(v)
            }
            IndexOf => { let items = self.as_list(dom, arg(0)); let mut found = -1i64; for (i, x) in items.iter().enumerate() { if self.v_eq(dom, x, arg(1)) { found = i as i64; break; } } Ok(V::Int(found)) }
            ListIndexStrict => { let items = self.as_list(dom, arg(0)); match items.iter().position(|x| self.v_eq(dom, x, arg(1))) { Some(i) => Ok(V::Int(i as i64)), None => Err(ExecError::Type("index: value not found".into())) } }
            Count => { let items = self.as_list(dom, arg(0)); let n = items.iter().filter(|x| self.v_eq(dom, x, arg(1))).count(); Ok(V::Int(n as i64)) }
            Any => { let items = self.as_list(dom, arg(0)); Ok(V::Bool(items.iter().any(|v| v.as_int().unwrap_or(0) != 0))) }
            All => { let items = self.as_list(dom, arg(0)); Ok(V::Bool(items.iter().all(|v| v.as_int().unwrap_or(0) != 0))) }
            // ---- numbers / introspection ----
            MinList => { let items = self.as_list(dom, arg(0)); let mut best = items.first().cloned().unwrap_or(V::Int(0)); for v in &items { if v.as_int().unwrap_or(0) < best.as_int().unwrap_or(0) { best = v.clone(); } } Ok(best) }
            MaxList => { let items = self.as_list(dom, arg(0)); let mut best = items.first().cloned().unwrap_or(V::Int(0)); for v in &items { if v.as_int().unwrap_or(0) > best.as_int().unwrap_or(0) { best = v.clone(); } } Ok(best) }
            Min => Ok(if iarg(1) < iarg(0) { arg(1).clone() } else { arg(0).clone() }),
            Max => Ok(if iarg(1) > iarg(0) { arg(1).clone() } else { arg(0).clone() }),
            Abs => Ok(V::Int(iarg(0).abs())),
            Copy => {
                let vals = self.as_list(dom, arg(0));
                // preserve the container kind (dict vs list vs tuple)
                let tag = match self.own(dom, arg(0)) { Some((od, h)) => self.rt.obj_tag(od, h).unwrap_or(crate::managed::tags::LIST), None => crate::managed::tags::LIST };
                let vals: Vec<V> = vals.into_iter().map(|v| self.to_local(dom, v)).collect();
                let data = crate::caps::encode_seq(&vals.iter().map(v_to_wire).collect::<Vec<_>>());
                let kids: Vec<crate::managed::Handle> = vals.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect();
                match self.rt.heap_alloc(dom, tag, kids.clone()) { Some(h) => { self.rt.set_obj(dom, h, data, kids); Ok(V::Obj(h)) } None => Ok(V::Int(0)) }
            }
            TypeOf => { let t = match arg(0) { V::Int(_) => "int", V::Bool(_) => "bool", V::Str(_) => "str", _ => match self.own(dom, arg(0)) { Some((od,h)) => match self.rt.obj_tag(od,h) { Some(t) if t==crate::managed::tags::DICT => "dict", Some(t) if t==crate::managed::tags::TUPLE => "tuple", Some(t) if t==crate::managed::tags::STR => "str", _ => "list" }, None => "int" } }; Ok(self.mk_str_str(dom, t.to_string())) }
            Range1 => { let a1 = iarg(0); let mut out = Vec::new(); let mut i = 0; while i < a1 { out.push(V::Int(i)); i += 1; } Ok(self.mk_list_from(dom, out)) }
            Range => { let (a0, a1) = (iarg(0), iarg(1)); let mut out = Vec::new(); let mut i = a0; while i < a1 { out.push(V::Int(i)); i += 1; } Ok(self.mk_list_from(dom, out)) }
            Contains => { let items = self.as_list(dom, arg(0)); Ok(V::Bool(items.iter().any(|x| self.v_eq(dom, x, arg(1))))) }
            DictPop => {
                let d = arg(0).clone(); let mut flat = self.as_list(dom, arg(0));
                let mut p = 0; let mut found = None;
                while p + 1 < flat.len() { if self.v_eq(dom, &flat[p], arg(1)) { found = Some(flat[p + 1].clone()); let mut nf = Vec::new(); let mut q = 0; while q + 1 < flat.len() { if q != p { nf.push(flat[q].clone()); nf.push(flat[q+1].clone()); } q += 2; } flat = nf; break; } p += 2; }
                if let Some((od, h)) = self.own(dom, arg(0)) { let data = crate::caps::encode_seq(&flat.iter().map(v_to_wire).collect::<Vec<_>>()); let kids: Vec<crate::managed::Handle> = flat.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect(); self.rt.set_obj(od, h, data, kids); }
                match found { Some(v) => Ok(v), None => match args.get(2) { Some(d) => Ok(d.clone()), None => Err(ExecError::Type("dict.pop: key not found".into())) } }
            }
            DictUpdate => {
                let mut flat = self.as_list(dom, arg(0));
                let src = self.as_list(dom, arg(1));
                let mut q = 0; while q + 1 < src.len() { let k = src[q].clone(); let v = src[q+1].clone(); let mut p = 0; let mut done = false; while p + 1 < flat.len() { if self.v_eq(dom, &flat[p], &k) { flat[p+1] = v.clone(); done = true; break; } p += 2; } if !done { flat.push(k); flat.push(v); } q += 2; }
                if let Some((od, h)) = self.own(dom, arg(0)) { let data = crate::caps::encode_seq(&flat.iter().map(v_to_wire).collect::<Vec<_>>()); let kids: Vec<crate::managed::Handle> = flat.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect(); self.rt.set_obj(od, h, data, kids); }
                Ok(arg(0).clone())
            }
            SetDefault => {
                let mut flat = self.as_list(dom, arg(0));
                let mut p = 0; let mut found = None;
                while p + 1 < flat.len() { if self.v_eq(dom, &flat[p], arg(1)) { found = Some(flat[p + 1].clone()); break; } p += 2; }
                if found.is_none() { flat.push(arg(1).clone()); flat.push(arg(2).clone()); if let Some((od, h)) = self.own(dom, arg(0)) { let data = crate::caps::encode_seq(&flat.iter().map(v_to_wire).collect::<Vec<_>>()); let kids: Vec<crate::managed::Handle> = flat.iter().filter_map(|v| if let V::Obj(x)=v {Some(*x)} else {None}).collect(); self.rt.set_obj(od, h, data, kids); } }
                Ok(found.unwrap_or_else(|| arg(2).clone()))
            }
            OkNew => Ok(V::Result { ok: true, payload: alloc::boxed::Box::new(arg(0).clone()) }),
            ErrNew => Ok(V::Result { ok: false, payload: alloc::boxed::Box::new(arg(0).clone()) }),
            IsOk => Ok(V::Bool(matches!(arg(0), V::Result { ok: true, .. }))),
            IsErr => Ok(V::Bool(!matches!(arg(0), V::Result { ok: true, .. }))),
            Unwrap => match arg(0) { V::Result { ok: true, payload } => Ok((**payload).clone()), V::Result { ok: false, payload } => Err(ExecError::Type(alloc::format!("unwrap() on Err({})", payload.display()))), other => Ok(other.clone()) },
            UnwrapErr => match arg(0) { V::Result { ok: false, payload } => Ok((**payload).clone()), V::Result { payload, .. } => Ok((**payload).clone()), other => Ok(other.clone()) },
            OkVal => match arg(0) { V::Result { ok: true, payload } => Ok((**payload).clone()), _ => Ok(V::Int(0)) },
            ErrVal => match arg(0) { V::Result { ok: false, payload } => Ok((**payload).clone()), _ => Ok(V::Int(0)) },
            UnwrapOr => match arg(0) { V::Result { ok: true, payload } => Ok((**payload).clone()), _ => Ok(arg(1).clone()) },
            Expect => match arg(0) { V::Result { ok: true, payload } => Ok((**payload).clone()), V::Result { ok: false, payload } => Err(ExecError::Type(alloc::format!("expect: {}: {}", self.fmt_val(dom, arg(1)), payload.display()))), other => Ok(other.clone()) },
            MapOk => match arg(0) { V::Result { ok: true, payload } => Ok(V::Result { ok: true, payload: alloc::boxed::Box::new(V::Int(payload.as_int().unwrap_or(0).wrapping_add(iarg(1)))) }), other => Ok(other.clone()) },
            MapErr => match arg(0) { V::Result { ok: false, payload } => Ok(V::Result { ok: false, payload: alloc::boxed::Box::new(V::Int(payload.as_int().unwrap_or(0).wrapping_add(iarg(1)))) }), other => Ok(other.clone()) },
            AndThen => match arg(0) { V::Result { ok: true, .. } => Ok(V::Result { ok: true, payload: alloc::boxed::Box::new(arg(1).clone()) }), other => Ok(other.clone()) },
            // Network builtins return plain values (fd/n/line) so scripts like
            // `let fd = net_connect(); if fd < 0 {...}` and `print(net_recv_line(fd))` work.
            NetConnect => { let p = iarg(0); let r = match self.host.as_mut() { Some(h) => h.net_connect(p), None => -1 }; Ok(V::Int(r)) }
            NetClose => { let fd = iarg(0); if let Some(h) = self.host.as_mut() { let _ = h.net_close(fd); } Ok(V::Int(0)) }
            NetRecvLine => { let fd = iarg(0); let s = match self.host.as_mut() { Some(h) => h.net_recv_line(fd), None => alloc::string::String::new() }; Ok(self.mk_str_str(dom, s)) }
            NetTryRecv => { let fd = iarg(0); let r = match self.host.as_mut() { Some(h) => h.net_try_recv_line(fd), None => None }; match r { Some(s) => Ok(V::Result { ok: true, payload: alloc::boxed::Box::new(self.mk_str_str(dom, s)) }), None => Ok(V::Result { ok: false, payload: alloc::boxed::Box::new(V::Int(0)) }) } }
            NetSend => { let fd = iarg(0); let msg = self.fmt_val(dom, arg(1)); let n = match self.host.as_mut() { Some(h) => h.net_send(fd, &msg), None => -1 }; Ok(V::Int(n)) }
            Str => Ok(self.mk_str_str(dom, self.fmt_val(dom, arg(0)))),
            ToTuple => {
                let items = self.as_list(dom, arg(0));
                let items: Vec<V> = items.into_iter().map(|v| self.to_local(dom, v)).collect();
                let data = crate::caps::encode_seq(&items.iter().map(v_to_wire).collect::<Vec<_>>());
                let kids: Vec<crate::managed::Handle> = items.iter().filter_map(|v| if let V::Obj(h)=v {Some(*h)} else {None}).collect();
                match self.rt.heap_alloc(dom, crate::managed::tags::TUPLE, kids.clone()) { Some(h) => { self.rt.set_obj(dom, h, data, kids); Ok(V::Obj(h)) } None => Ok(V::Int(0)) }
            }
            Pow => { let (mut base, mut e) = (iarg(0), iarg(1)); let mut acc: i64 = 1; if e < 0 { return Ok(V::Int(0)); } while e > 0 { if e & 1 == 1 { acc = acc.wrapping_mul(base); } e >>= 1; if e > 0 { base = base.wrapping_mul(base); } } Ok(V::Int(acc)) }
            FloorDiv => { let (x, y) = (iarg(0), iarg(1)); if y == 0 { return Err(ExecError::Type("div0".into())); } let q = x / y; let r = x % y; Ok(V::Int(if r != 0 && ((r < 0) != (y < 0)) { q - 1 } else { q })) }
            #[allow(unreachable_patterns)]
            _ => Err(ExecError::Type("unhandled builtin".into())),
        }
    }

    fn mk_str_str(&mut self, dom: usize, s: alloc::string::String) -> V {
        match self.rt.str_new(dom, s.as_bytes()) { Some(h) => V::Obj(h), None => V::Int(0) }
    }

    fn do_return(&mut self, id: usize, v: V) {        let fr = self.execs[id].frames.pop();
        match fr {
            Some(f) if self.execs[id].frames.len() >= 1 && !self.execs[id].frames.is_empty() => {
                self.execs[id].stack.truncate(f.base);
                self.execs[id].stack.push(v);
            }
            _ => { // returned from entry
                self.execs[id].stack.clear();
                self.execs[id].stack.push(v);
                self.execs[id].state = DState::Done;
                self.execs[id].done = true;
            }
        }
    }

    /// Spawn a task running function `func` with `args` in the same program as exec `caller`.
    /// A generator task starts suspended (driven by GenNext); a normal task is Ready.
    fn spawn_task(&mut self, caller: usize, func: usize, args: Vec<V>, gen: bool) -> Result<usize, ExecError> {
        let prog = self.execs[caller].prog;
        let pi = prog as usize;
        if func >= self.progs[pi].funcs.len() { return Err(ExecError::Type("spawn: bad func".into())); }
        let f = &self.progs[pi].funcs[func];
        let nloc = f.nlocals as usize;
        let mut stack: Vec<V> = Vec::with_capacity(nloc);
        for k in 0..nloc { stack.push(args.get(k).cloned().unwrap_or(V::Int(0))); }
        let dom = self.execs[caller].dom;
        self.execs.push(Exec {
            prog, frames: alloc::vec![Frame { func: func as u16, pc: 0, base: 0 }],
            stack, state: if gen { DState::Blocked } else { DState::Ready }, dom,
            gen, yielded: None, done: false, waiting_on: None,
        });
        Ok(self.execs.len() - 1)
    }
}
impl V {
    fn truthy(&self) -> bool {
        match self { V::Int(i) => *i != 0, V::Bool(b) => *b, V::Str(s) => !s.is_empty(), V::Obj(_) | V::Ref(_) | V::Result { .. } => true }
    }    fn as_int(&self) -> Result<i64, ExecError> {
        match self {
            V::Int(i) => Ok(*i),
            V::Bool(b) => Ok(*b as i64),
            // Coerce a Result to its payload (matches Opal's `let fd = net_connect(); fd < 0`).
            V::Result { payload, .. } => payload.as_int(),
            _ => Err(ExecError::Type("expected int".into())),
        }
    }
}

/// Encode a runtime value into the family value wire format (heap objects as handles).
fn v_to_wire(v: &V) -> crate::caps::WireVal {
    use crate::caps::WireVal;
    match v {
        V::Int(i) => WireVal::Int(*i),
        V::Bool(b) => WireVal::Bool(*b),
        V::Str(s) => WireVal::Int(s.len() as i64), // scalars carried as Int (strings are heap Obj)
        V::Obj(h) => WireVal::List(*h),
        V::Ref(r) => WireVal::List(r.handle),
        V::Result { ok, payload } => WireVal::Result(*ok, alloc::boxed::Box::new(v_to_wire(payload))),
    }
}

/// Decode a family wire value back into a runtime value in domain `dom`.
fn wire_to_v(it: &Interp, dom: usize, w: crate::caps::WireVal) -> V {
    use crate::caps::WireVal;
    match w {
        WireVal::Int(i) => V::Int(i),
        WireVal::Bool(b) => V::Bool(b),
        WireVal::Str(h) | WireVal::List(h) | WireVal::Dict(h) | WireVal::Tuple(h) => V::Obj(h),
        WireVal::Result(_, v) => wire_to_v(it, dom, *v),
        WireVal::Gen(t) => V::Int(t as i64),
    }
}

/// Simple `str.format` / `%`-format supporting `{}`, `{n}` and `%s`/`%d`/`%%`.
fn simple_format(fmt: &str, args: &[alloc::string::String]) -> alloc::string::String {
    let mut out = alloc::string::String::new();
    let mut auto = 0usize;
    let mut it = fmt.chars().peekable();
    while let Some(c) = it.next() {
        if c == '{' {
            if it.peek() == Some(&'{') { it.next(); out.push('{'); continue; }
            // read up to '}' -> "index:spec" (either part optional)
            let mut inner = alloc::string::String::new();
            while let Some(&n) = it.peek() { if n == '}' { it.next(); break; } inner.push(n); it.next(); }
            let (idx_s, spec) = match inner.split_once(':') { Some((a, b)) => (a, b), None => (inner.as_str(), "") };
            let k = if idx_s.is_empty() { let k = auto; auto += 1; k } else { idx_s.trim().parse::<usize>().unwrap_or(0) };
            let raw = args.get(k).map(|s| s.as_str()).unwrap_or("");
            out.push_str(&apply_fmt_spec(raw, spec));
        } else if c == '%' {
            let k = auto;
            match it.next() {
                Some('%') => { out.push('%'); continue; }
                Some('d') | Some('i') | Some('s') | Some('f') => { auto += 1; out.push_str(args.get(k).map(|s| s.as_str()).unwrap_or("")); }
                Some(o) => { out.push('%'); out.push(o); }
                None => out.push('%'),
            }
        } else if c == '}' && it.peek() == Some(&'}') { it.next(); out.push('}'); }
        else { out.push(c); }
    }
    out
}

/// Apply a `str.format` field spec: `[fill][align][0][width][type]`, e.g. `>5`, `^5`,
/// `05d`, `<5`. Also handles zero-padding.
fn apply_fmt_spec(raw: &str, spec: &str) -> alloc::string::String {
    if spec.is_empty() { return alloc::string::String::from(raw); }
    let chars: alloc::vec::Vec<char> = spec.chars().collect();
    let mut i = 0;
    let mut fill = ' ';
    let mut align = '\0';
    // optional fill char (anything) followed by align (< > ^)
    if chars.len() >= 2 && matches!(chars[1], '<' | '>' | '^') { fill = chars[0]; align = chars[1]; i = 2; }
    else if !chars.is_empty() && matches!(chars[0], '<' | '>' | '^') { align = chars[0]; i = 1; }
    let mut zero = false;
    if i < chars.len() && chars[i] == '0' { zero = true; i += 1; }
    let mut width = 0usize;
    while i < chars.len() && chars[i].is_ascii_digit() { width = width * 10 + (chars[i] as usize - '0' as usize); i += 1; }
    if width <= raw.chars().count() { return alloc::string::String::from(raw); }
    let pad = width - raw.chars().count();
    let fillc = if zero { '0' } else { fill };
    let a = if align == '\0' { if zero { '>' } else { '<' } } else { align };
    let mut s = alloc::string::String::new();
    match a {
        '>' => { for _ in 0..pad { s.push(fillc); } s.push_str(raw); }
        '^' => { let l = pad / 2; let r = pad - l; for _ in 0..l { s.push(fillc); } s.push_str(raw); for _ in 0..r { s.push(fillc); } }
        _ => { s.push_str(raw); for _ in 0..pad { s.push(fillc); } }
    }
    s
}

fn v_equal(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::Int(x), V::Int(y)) => x == y,
        (V::Bool(x), V::Bool(y)) => x == y,
        (V::Str(x), V::Str(y)) => x == y,
        (V::Obj(x), V::Obj(y)) => x == y,
        (V::Int(x), V::Bool(y)) | (V::Bool(y), V::Int(x)) => (*x != 0) == *y,
        _ => false,
    }
}

// ---- frontends (EarthVm/toolchain side) ----
mod mini {
    use super::{Instr, Program, Func};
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
                b')' => { o.push(Tk::Op(")".into())); i+=1; } b'[' => { o.push(Tk::Op("[".into())); i+=1; }
                b']' => { o.push(Tk::Op("]".into())); i+=1; } b':' if i+1 < b.len() && b[i+1]==b'=' => { o.push(Tk::Op(":=".into())); i+=2; } b':' => { o.push(Tk::Op(":".into())); i+=1; }
                b'.' => { o.push(Tk::Op(".".into())); i+=1; }
                b'{' => { o.push(Tk::Op("{".into())); i+=1; }
                b'}' => { o.push(Tk::Op("}".into())); i+=1; } b';' => { o.push(Tk::Op(";".into())); i+=1; }
                b',' => { o.push(Tk::Op(",".into())); i+=1; } b'=' => { o.push(Tk::Op("=".into())); i+=1; }
                _ => { i+=1; }
            }
        }
        o
    }

    pub struct Dialect { pub print_kw: &'static str }

    struct Cx<'a> { toks: &'a [Tk], code: Vec<Instr>, nlocals: u16, slots: Vec<(String, u16)>, print_kw: &'static str, fns: Vec<(String, u8)>, arr_len: Vec<(u16, u16)>, loops: Vec<(Vec<usize>, Vec<usize>, u32)> }

    /// Compile a MULTI-FUNCTION program. Entry is the function named `main` (or the
    /// first if none). Functions are parsed first (for the name->index table), then
    /// bodies compiled; entry is placed at index 0.
    pub fn compile_program(src: &str, d: &Dialect) -> Result<Program, String> {
        let toks = lex(src);
        // Pass 1: collect `func name(params) { body }` signatures + body token ranges.
        struct Def { name: String, params: Vec<String>, body_start: usize, body_end: usize, print_kw: &'static str }
        let mut defs: Vec<Def> = Vec::new();
        let mut p = 0usize;
        while p < toks.len() {
            if let Some(Tk::Id(w)) = toks.get(p) {
                if w == "func" || w == "fn" {
                    let name = match toks.get(p + 1) { Some(Tk::Id(n)) => n.clone(), _ => return Err("func name expected".into()) };
                    let mut q = p + 2;
                    let mut params = Vec::new();
                    // optional (params)
                    if matches!(toks.get(q), Some(Tk::Op(o)) if o == "(") {
                        q += 1;
                        while !matches!(toks.get(q), Some(Tk::Op(o)) if o == ")") {
                            if let Some(Tk::Id(pn)) = toks.get(q) { params.push(pn.clone()); }
                            q += 1;
                        }
                        q += 1; // ')'
                    }
                    // body { ... }
                    while !matches!(toks.get(q), Some(Tk::Op(o)) if o == "{") { if q>=toks.len() { return Err("func body expected".into()); } q += 1; }
                    q += 1;
                    let body_start = q;
                    let mut depth = 1;
                    while q < toks.len() {
                        match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { break; } }, _ => {} }
                        q += 1;
                    }
                    defs.push(Def { name, params, body_start, body_end: q, print_kw: d.print_kw });
                    p = q + 1;
                    continue;
                }
            }
            p += 1;
        }
        if defs.is_empty() { return Err("no functions".into()); }
        // entry index: main if present, else 0. Reorder so entry is func 0.
        let main_pos = defs.iter().position(|d| d.name == "main").unwrap_or(0);
        defs.swap(0, main_pos);
        let fns: Vec<(String, u8)> = defs.iter().enumerate().map(|(i, d)| (d.name.clone(), i as u8)).collect();
        // Pass 2: compile each function body.
        let mut funcs: Vec<Func> = Vec::new();
        for d in &defs {
            let body_toks = &toks[d.body_start..d.body_end];
            let mut cx = Cx { toks: body_toks, code: Vec::new(), nlocals: 0, slots: Vec::new(), print_kw: d.print_kw, fns: fns.clone(), arr_len: Vec::new(), loops: Vec::new() };
            // params become the first locals
            for pn in &d.params { let s = cx.nlocals; cx.nlocals += 1; cx.slots.push((pn.clone(), s)); }
            let mut q = 0usize;
            while q < cx.toks.len() { q = stmt(&mut cx, q)?; }
            cx.code.push(Instr::Halt);
            funcs.push(Func { name: d.name.clone(), nparams: d.params.len() as u8, nlocals: cx.nlocals, code: cx.code });
        }
        Ok(Program { funcs })
    }


    pub fn compile(src: &str, d: &Dialect) -> Result<(u16, Vec<Instr>), String> {
        let toks = lex(src);
        let mut cx = Cx { toks: &toks, code: Vec::new(), nlocals: 0, slots: Vec::new(), print_kw: d.print_kw, fns: Vec::new(), arr_len: Vec::new(), loops: Vec::new() };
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
                p = bool_expr(cx, p)?;                    // condition on stack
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
            Some(Tk::Id(w)) if w == "break" => {
                let j = cx.code.len(); cx.code.push(Instr::Jmp(0));
                if let Some(lp) = cx.loops.last_mut() { lp.0.push(j); }
                Ok(p + 1)
            }
            Some(Tk::Id(w)) if w == "continue" => {
                let j = cx.code.len(); cx.code.push(Instr::Jmp(0));
                if let Some(lp) = cx.loops.last_mut() { lp.1.push(j); }
                Ok(p + 1)
            }
            Some(Tk::Id(w)) if w == "for" => {
                // C-style: `for init; cond; post { body }`  (init may use `:=`)
                let mut p = p + 1;
                // init: `name := expr` or `name = expr` or `let name = expr`
                let init_is_decl = matches!(cx.toks.get(p), Some(Tk::Id(k)) if k == "let" || k == "var" || k == "val");
                let mp = if init_is_decl { p + 1 } else { p };
                let iname = match cx.toks.get(mp) { Some(Tk::Id(n)) => n.clone(), _ => return Err("for init name expected".into()) };
                let op = match cx.toks.get(mp + 1) { Some(Tk::Op(o)) if o == ":=" || o == "=" => o.clone(), _ => return Err("for init needs := or =".into()) };
                p = mp + 2;
                p = cmp_expr(cx, p)?;                 // init value on stack
                let islot = match cx.slots.iter().rev().find(|(x, _)| x == &iname) {
                    Some((_, sl)) => *sl,
                    None => { let sl = cx.nlocals; cx.nlocals += 1; cx.slots.push((iname.clone(), sl)); sl }
                };
                cx.code.push(Instr::Stash(islot)); cx.code.push(Instr::Pop);
                let _ = op;
                p = expect(cx, p, ";")?;
                let head = cx.code.len() as u32;
                p = bool_expr(cx, p)?;                  // cond
                let jz = cx.code.len(); cx.code.push(Instr::Jz(0));
                p = expect(cx, p, ";")?;
                // post: `name = expr` — find body '{' boundary; parse post now into a buffer
                let post_start = p;
                // scan to the body '{' (post tokens are between here and '{')
                let mut q = p;
                while !matches!(cx.toks.get(q), Some(Tk::Op(o)) if o == "{") { if q >= cx.toks.len() { return Err("for body expected".into()); } q += 1; }
                // body
                cx.loops.push((Vec::new(), Vec::new(), 0));
                let mut bp = q;
                bp = expect(cx, bp, "{")?; bp = block(cx, bp)?;
                let post_pc = cx.code.len() as u32;
                // post statement compiled after body (reparse from post_start limited to q)
                let _ = post_start;
                // inline post parse: reuse stmt on the original toks by temporarily... simplest:
                // post is `ident = expr` (the common case). Parse it directly:
                let pn = match cx.toks.get(p) { Some(Tk::Id(n)) => n.clone(), _ => return Err("for post expected".into()) };
                let mut pp = p + 1;
                pp = expect(cx, pp, "=")?;
                pp = cmp_expr(cx, pp)?;
                let pslot = match cx.slots.iter().rev().find(|(x, _)| x == &pn) { Some((_, sl)) => *sl, None => islot };
                cx.code.push(Instr::Stash(pslot)); cx.code.push(Instr::Pop);
                cx.code.push(Instr::Jmp(head));
                let end = cx.code.len() as u32;
                let (breaks, conts, _) = cx.loops.pop().unwrap();
                for j in breaks { if let Instr::Jmp(t) = &mut cx.code[j] { *t = end; } }
                for j in conts { if let Instr::Jmp(t) = &mut cx.code[j] { *t = post_pc; } }
                if let Instr::Jz(t) = &mut cx.code[jz] { *t = end; }
                Ok(bp)
            }
            Some(Tk::Id(w)) if w == "while" => {
                let head = cx.code.len() as u32;
                let mut p = bool_expr(cx, p + 1)?;
                let jz = cx.code.len(); cx.code.push(Instr::Jz(0));
                cx.loops.push((Vec::new(), Vec::new(), head));
                p = expect(cx, p, "{")?; p = block(cx, p)?;
                cx.code.push(Instr::Jmp(head));
                let end = cx.code.len() as u32;
                let (breaks, conts, _) = cx.loops.pop().unwrap();
                for j in breaks { if let Instr::Jmp(t) = &mut cx.code[j] { *t = end; } }
                for j in conts { if let Instr::Jmp(t) = &mut cx.code[j] { *t = head; } }
                if let Instr::Jz(t) = &mut cx.code[jz] { *t = end; }
                Ok(p)
            }
            Some(Tk::Id(w)) if w == cx.print_kw || w == "print" => {
                let mut p = p + 1;
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == "(") { p += 1; }
                p = bool_expr(cx, p)?;
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == ")") { p += 1; }
                cx.code.push(Instr::Print); Ok(p)
            }
            Some(Tk::Id(w)) if w == "let" || w == "var" || w == "val" => {
                let mut p = p + 1;
                let name = match cx.toks.get(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("name expected".into()) };
                // array decl: `let name : [ T ; N ]`  -> N consecutive local slots
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == ":") && matches!(cx.toks.get(p+1), Some(Tk::Op(o)) if o == "[") {
                    let mut q = p + 2; // skip ': ['
                    // skip element type tokens until ';'
                    while !matches!(cx.toks.get(q), Some(Tk::Op(o)) if o == ";" || o == "]") { q += 1; }
                    let n = if matches!(cx.toks.get(q), Some(Tk::Op(o)) if o == ";") {
                        let nv = match cx.toks.get(q+1) { Some(Tk::Int(v)) => *v as usize, _ => return Err("array size expected".into()) };
                        q += 2; nv
                    } else { q += 1; 0 };
                    // skip to ']'
                    while !matches!(cx.toks.get(q), Some(Tk::Op(o)) if o == "]") { q += 1; }
                    q += 1;
                    let base = cx.nlocals;
                    for _ in 0..n { cx.nlocals += 1; }
                    cx.slots.push((name, base));       // name -> base slot
                    cx.arr_len.push((base, n as u16));  // array bounds by base slot
                    // zero-initialize
                    for k in 0..n { cx.code.push(Instr::PushInt(0)); cx.code.push(Instr::Stash(base + k as u16)); cx.code.push(Instr::Pop); }
                    return Ok(q);
                }
                if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == "=") { p += 1; }
                p = bool_expr(cx, p)?;
                let slot = cx.nlocals; cx.nlocals += 1; cx.slots.push((name, slot)); cx.code.push(Instr::Stash(slot)); cx.code.push(Instr::Pop); Ok(p)
            }
            Some(Tk::Id(w)) if w == "return" => {
                let p = p + 1;
                let p = if matches!(cx.toks.get(p), Some(Tk::Op(o)) if o == "}") { cx.code.push(Instr::PushInt(0)); p } else { bool_expr(cx, p)? };
                cx.code.push(Instr::Return);
                Ok(p)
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
                if matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == "[") {
                    let base = match cx.slots.iter().rev().find(|(x,_)| x == name) { Some((_,s)) => *s, None => { return Ok(p + 1); } };
                    let alen = cx.arr_len.iter().rev().find(|(b,_)| *b == base).map(|(_,n)| *n).unwrap_or(0);
                    let mut q = p + 2;
                    q = cmp_expr(cx, q)?;          // index
                    q = expect(cx, q, "]")?;
                    q = expect(cx, q, "=")?;
                    q = cmp_expr(cx, q)?;          // value
                    cx.code.push(Instr::StoreIdx(base, alen));
                    return Ok(q);
                }
                // method-call statement: a.push(v) / a.set(i,v) (value discarded)
                if matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == ".") {
                    let q = factor(cx, p)?;
                    cx.code.push(Instr::Pop);
                    return Ok(q);
                }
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
    // boolean level: or < and < cmp < expr. Produces a truthy value on the stack.
    fn bool_expr(cx: &mut Cx, p: usize) -> Result<usize, String> { p_or(cx, p) }
    // Short-circuit `or`: a or b -> if a truthy result true (skip b) else result b.
    // Result is a Bool (Go/Kotlin/Dart semantics). Uses only Jz/Jmp/PushBool.
    fn p_or(cx: &mut Cx, mut p: usize) -> Result<usize, String> {
        // collect and-chains separated by `or`
        let mut starts: Vec<usize> = Vec::new();   // pc where each operand begins
        let mut jz_sites: Vec<usize> = Vec::new();
        let mut true_jmps: Vec<usize> = Vec::new();
        loop {
            starts.push(cx.code.len());
            p = p_and(cx, p)?;                     // operand on stack
            if matches!(cx.toks.get(p), Some(Tk::Id(w)) if w == "or") {
                // if truthy -> PushBool(true); Jmp end ; else fall to next operand
                let jz = cx.code.len(); cx.code.push(Instr::Jz(0));
                jz_sites.push(jz);
                cx.code.push(Instr::PushBool(true));
                let j = cx.code.len(); cx.code.push(Instr::Jmp(0)); true_jmps.push(j);
                let here = cx.code.len() as u32; if let Instr::Jz(t) = &mut cx.code[jz] { *t = here; }
                p = p + 1;                          // consume `or`
            } else { break; }
        }
        let end = cx.code.len() as u32;
        for j in true_jmps { if let Instr::Jmp(t) = &mut cx.code[j] { *t = end; } }
        Ok(p)
    }
    // Short-circuit `and`: a and b -> if a falsey result false (skip b) else result b.
    fn p_and(cx: &mut Cx, mut p: usize) -> Result<usize, String> {
        let mut jz_sites: Vec<usize> = Vec::new();
        loop {
            p = p_not(cx, p)?;                     // operand on stack
            if matches!(cx.toks.get(p), Some(Tk::Id(w)) if w == "and") {
                let jz = cx.code.len(); cx.code.push(Instr::Jz(0)); jz_sites.push(jz);
                p = p + 1;                          // consume `and`
            } else { break; }
        }
        if !jz_sites.is_empty() {
            let done_jmps: Vec<usize> = (0..0).collect(); let _ = done_jmps;
            // result is the last operand (a Bool); if any earlier operand falsey -> false.
            let end_before_false = cx.code.len();
            let done = cx.code.len(); cx.code.push(Instr::Jmp(0)); let done_pc = done;
            let false_lbl = cx.code.len() as u32; cx.code.push(Instr::PushBool(false));
            let end = cx.code.len() as u32;
            for j in jz_sites { if let Instr::Jz(t) = &mut cx.code[j] { *t = false_lbl; } }
            if let Instr::Jmp(t) = &mut cx.code[done_pc] { *t = end; }
            let _ = end_before_false;
        }
        Ok(p)
    }
    fn p_not(cx: &mut Cx, p: usize) -> Result<usize, String> {
        if matches!(cx.toks.get(p), Some(Tk::Id(w)) if w == "not") { let q = cmp_expr(cx, p + 1)?; cx.code.push(Instr::Not); Ok(q) }
        else { cmp_expr(cx, p) }
    }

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
            Some(Tk::Str(sv)) => { cx.code.push(Instr::StrLit(sv.clone())); Ok(p + 1) }
            Some(Tk::Op(o)) if o == "(" => { let p2 = cmp_expr(cx, p + 1)?; Ok(expect(cx, p2, ")")?) }
            Some(Tk::Op(o)) if o == "-" => { let p2 = factor(cx, p + 1)?; cx.code.push(Instr::Neg); Ok(p2) }
            Some(Tk::Id(n)) => {
                let n2 = n.clone();
                // function call `name(args...)`?
                if matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == "(") && cx.fns.iter().any(|(nm,_)| nm==&n2) {
                    let fi = cx.fns.iter().find(|(nm,_)| nm==&n2).unwrap().1;
                    let mut q = p + 2; let mut argc = 0u8;
                    while !matches!(cx.toks.get(q), Some(Tk::Op(o)) if o == ")") {
                        q = cmp_expr(cx, q)?; argc += 1;
                        if matches!(cx.toks.get(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                    }
                    q += 1; // ')'
                    cx.code.push(Instr::Call(fi as u16, argc));
                    return Ok(q);
                }
                // builtin: vec_new(cap) -> heap-backed dynamic array handle
                if n2 == "vec_new" && matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == "(") {
                    let mut q = p + 2;
                    q = cmp_expr(cx, q)?;                 // capacity expr
                    q = expect(cx, q, ")")?;
                    cx.code.push(Instr::VecNew);
                    return Ok(q);
                }
                // method call: a.push(v) / a.len() / a.get(i) / a.set(i,v)
                if matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == ".") {
                    if let Some(Tk::Id(m)) = cx.toks.get(p + 2) {
                        let m = m.clone();
                        let mut q = p + 3;
                        q = expect(cx, q, "(")?;
                        // load receiver
                        match cx.slots.iter().rev().find(|(x,_)| x == &n2) { Some((_,s)) => cx.code.push(Instr::Load(*s)), None => cx.code.push(Instr::PushInt(0)) }
                        match m.as_str() {
                            "len" => { q = expect(cx, q, ")")?; cx.code.push(Instr::VecLen); }
                            "chars" => { q = expect(cx, q, ")")?; cx.code.push(Instr::StrCharCount); }
                            "get" => { q = cmp_expr(cx, q)?; q = expect(cx, q, ")")?; cx.code.push(Instr::VecGet); }
                            "push" => { q = cmp_expr(cx, q)?; q = expect(cx, q, ")")?; cx.code.push(Instr::VecPush); }
                            "set" => { q = cmp_expr(cx, q)?; q = expect(cx, q, ",")?; q = cmp_expr(cx, q)?; q = expect(cx, q, ")")?; cx.code.push(Instr::VecSet); cx.code.push(Instr::PushInt(0)); }
                            _ => return Err(alloc::format!("unknown method `{}`", m)),
                        }
                        return Ok(q);
                    }
                }
                if matches!(cx.toks.get(p + 1), Some(Tk::Op(o)) if o == "[") {
                    let base = match cx.slots.iter().rev().find(|(x,_)| x == &n2) { Some((_,s)) => *s, None => 0 };
                    let alen = cx.arr_len.iter().rev().find(|(b,_)| *b == base).map(|(_,n)| *n).unwrap_or(0);
                    let mut q = p + 2;
                    q = cmp_expr(cx, q)?;          // index expr
                    q = expect(cx, q, "]")?;
                    cx.code.push(Instr::LoadIdx(base, alen));
                    return Ok(q);
                }
                match cx.slots.iter().rev().find(|(x,_)| x == &n2) { Some((_,s)) => cx.code.push(Instr::Load(*s)), None => cx.code.push(Instr::PushInt(0)) }
                Ok(p + 1)
            }
            _ => { cx.code.push(Instr::PushInt(0)); Ok(p + 1) }
        }
    }
}

pub fn compile_golike(src: &str) -> Result<(u16, Vec<Instr>), String> { mini::compile(src, &mini::Dialect { print_kw: "print" }) }
/// Core stdlib, WRITTEN IN THE LANGUAGE ITSELF (not builtins) — proving the language
/// expresses its own algorithms. Only `print` + arithmetic/control flow are used, so
/// it type-checks and runs on the same frontend/backend. Users call these as normal
/// functions. (This is the "stdlib is written in the target language" principle; the
/// primitive layer beneath — alloc/GC/IO — lives in the shared Nodule runtime.)
pub const CORE_STDLIB: &str = r#"
func abs(x) { if x < 0 { return 0 - x }
  return x }
func min(a, b) { if a < b { return a }
  return b }
func max(a, b) { if a > b { return a }
  return b }
func gcd(a, b) { while b != 0 { let t = b
    b = a % b
    a = t }
  return a }
func pow(base, exp) { let r = 1
  let i = 0
  while i < exp { r = r * base
    i = i + 1 }
  return r }
func fib(n) { if n < 2 { return n }
  return fib(n - 1) + fib(n - 2) }
func clamp(x, lo, hi) { if x < lo { return lo }
  if x > hi { return hi }
  return x }
func sum_squares(n) { let a: [i64; 64]
  let i = 0
  while i < n { a[i] = i * i
    i = i + 1 }
  let s = 0
  i = 0
  while i < n { s = s + a[i]
    i = i + 1 }
  return s }
func sort_demo() { let a: [i64; 8]
  a[0] = 5
  a[1] = 3
  a[2] = 8
  a[3] = 1
  a[4] = 9
  a[5] = 2
  a[6] = 7
  a[7] = 4
  let i = 0
  while i < 7 { let m = i
    let j = i + 1
    while j < 8 { if a[j] < a[m] { m = j }
      j = j + 1 }
    let t = a[i]
    a[i] = a[m]
    a[m] = t
    i = i + 1 }
  // sorted ascending 1..9(minus 6): first=1, last=9 -> 109
  return a[0] * 100 + a[7] }
func vec_sum(n) { let v = vec_new(0)
  let i = 0
  while i < n { v.push(i)
    i = i + 1 }
  let s = 0
  i = 0
  while i < v.len() { s = s + v.get(i)
    i = i + 1 }
  return s }
func vec_sort_check() { let v = vec_new(0)
  v.push(5)
  v.push(3)
  v.push(8)
  v.push(1)
  v.push(9)
  let i = 0
  while i < v.len() { let j = i + 1
    while j < v.len() { if v.get(j) < v.get(i) { let t = v.get(i)
        v.set(i, v.get(j))
        v.set(j, t) }
      j = j + 1 }
    i = i + 1 }
  // sorted 1,3,5,8,9 -> first*100+last = 109
  return v.get(0) * 100 + v.get(v.len() - 1) }
func greet(name) { return "Hello, " + name + "!" }
func str_len_of(s) { return s.len() }
func repeat_str(s, n) { let acc = ""
  let i = 0
  while i < n { acc = acc + s
    i = i + 1 }
  return acc }
"#;

/// Wrap a bare statement body (a "script" with no `func`/`fn` declarations) into a
/// `func main { ... }` so script-style sources get the stdlib entry point. Sources
/// that already declare functions are returned unchanged.
fn ensure_main(src: &str) -> alloc::string::String {
    let has_fn = src.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|w| w == "func" || w == "fn");
    if has_fn { return alloc::string::String::from(src); }
    let mut out = alloc::string::String::from("func main() {\n");
    out.push_str(src);
    out.push_str("\n}\n");
    out
}

pub fn compile_golike_with_std(src: &str) -> Result<Program, String> {
    let src = ensure_main(src);
    let mut full = alloc::string::String::from(CORE_STDLIB);
    full.push_str(&src);
    mini::compile_program(&full, &mini::Dialect { print_kw: "print" })
}

pub fn compile_golike_program(src: &str) -> Result<Program, String> { mini::compile_program(src, &mini::Dialect { print_kw: "print" }) }
pub fn compile_kotlinlike_program(src: &str) -> Result<Program, String> { mini::compile_program(src, &mini::Dialect { print_kw: "println" }) }
pub fn compile_dartlike_program(src: &str) -> Result<Program, String> { mini::compile_program(src, &mini::Dialect { print_kw: "write" }) }

/// Like the above, but prepend the shared core stdlib (abs/min/max/gcd/pow/fib/clamp,
/// array/string/vec helpers) so every dialect has the same standard library.
pub fn compile_kotlinlike_with_std(src: &str) -> Result<Program, String> {
    let src = ensure_main(src);
    let mut full = alloc::string::String::from(CORE_STDLIB);
    full.push_str(&src);
    mini::compile_program(&full, &mini::Dialect { print_kw: "println" })
}
pub fn compile_dartlike_with_std(src: &str) -> Result<Program, String> {
    let src = ensure_main(src);
    let mut full = alloc::string::String::from(CORE_STDLIB);
    full.push_str(&src);
    mini::compile_program(&full, &mini::Dialect { print_kw: "write" })
}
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
    fn functions_and_recursion() {
        // fact(n) = n<=1 ? 1 : n*fact(n-1); fact(5)=120
        let prog = compile_golike_program(
            "func fact(n) { if n <= 1 { return 1 }\nreturn n * fact(n - 1) }\nfunc main() { print(fact(5)) }").unwrap();
        let mut it = Interp::new(1_000_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["120".to_string()]);
    }

    #[test]
    fn kotlinlike_has_stdlib() {
        let prog = compile_kotlinlike_with_std("func main() { println(fib(10))\nprintln(gcd(48,36)) }").unwrap();
        let mut it = Interp::new(5_000_000);
        let id = it.spawn_program("k", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["55".to_string(), "12".to_string()]);
    }

    #[test]
    fn core_stdlib_written_in_language() {
        let prog = compile_golike_with_std(
            "func main() { print(fib(10) + gcd(48, 36) + pow(2, 10) + abs(0 - 7) + max(3, 9) + clamp(100, 0, 50)) }").unwrap();
        // fib(10)=55, gcd=12, pow=1024, abs=7, max=9, clamp=50 => 1157
        let mut it = Interp::new(5_000_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["1157".to_string()]);
    }

    #[test]
    fn array_bounds_checked() {
        // Out-of-bounds index must trap in the interpreter (not read/write garbage).
        let src = "func main() { let a: [i64; 3]\na[0] = 7\nprint(a[5]) }";
        let prog = compile_golike_program(src).unwrap();
        let mut it = Interp::new(100_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        assert!(it.run().is_err(), "OOB index should be a runtime error");
        let _ = id;
        // in-bounds still fine
        let ok = compile_golike_program("func main() { let a: [i64; 3]\na[2] = 9\nprint(a[2]) }").unwrap();
        let mut it2 = Interp::new(100_000);
        let id2 = it2.spawn_program("g", GcPolicy::MarkSweep, ok);
        it2.run().unwrap();
        assert_eq!(it2.output(id2), vec!["9".to_string()]);
    }

    #[test]
    fn arrays_and_indexing() {
        // fill a[0..5]=i*i, then sum -> 0+1+4+9+16=30
        let src = "func main() { let a: [i64; 5]\nlet i = 0\nwhile i < 5 { a[i] = i * i\ni = i + 1 }\nlet s = 0\ni = 0\nwhile i < 5 { s = s + a[i]\ni = i + 1 }\nprint(s) }";
        let prog = compile_golike_program(src).unwrap();
        let mut it = Interp::new(1_000_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["30".to_string()]);
    }

    #[test]
    fn heap_dynamic_array() {
        // vec_new(0) auto-grows; push 0,10,20,30; sum via get -> 60
        let src = "func main() { let v = vec_new(0)\nlet i = 0\nwhile i < 4 { v.push(i * 10)\ni = i + 1 }\nprint(v.len())\nlet s = 0\ni = 0\nwhile i < v.len() { s = s + v.get(i)\ni = i + 1 }\nprint(s) }";
        let prog = compile_golike_program(src).unwrap();
        let mut it = Interp::new(1_000_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["4".to_string(), "60".to_string()]);
    }

    #[test]
    fn stdlib_array_algorithms() {
        // sum_squares(5) = 0+1+4+9+16 = 30 ; sort_demo() = 1*100+9 = 109
        let prog = compile_golike_with_std(
            "func main() { print(sum_squares(5))\nprint(sort_demo())\nprint(vec_sum(10))\nprint(vec_sort_check())\nprint(greet(\"World\"))\nprint(str_len_of(\"abcde\"))\nprint(repeat_str(\"ab\", 3)) }").unwrap();
        let mut it = Interp::new(5_000_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        // sum_squares(5)=30, sort_demo=109, vec_sum(10)=45, vec_sort_check=109,
        // greet="Hello, World!", strlen=5, repeat="ababab"
        assert_eq!(it.output(id), vec!["30".to_string(), "109".to_string(), "45".to_string(), "109".to_string(),
            "Hello, World!".to_string(), "5".to_string(), "ababab".to_string()]);
    }

    #[test]
    fn heap_strings_concat_len_cmp() {
        // Strings are heap objects on the shared runtime: concat, char-length,
        // equality and ordering, all via the language surface.
        let src = "func main() { let a = \"hel\"\nlet b = \"lo\"\nlet c = a + b\nprint(c)\nprint(c.len())\nprint(c.chars())\nif c == \"hello\" { print(1) }\nif \"abc\" < \"abd\" { print(2) } }";
        let prog = compile_golike_program(src).unwrap();
        let mut it = Interp::new(1_000_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["hello".to_string(), "5".to_string(), "5".to_string(), "1".to_string(), "2".to_string()]);
    }

    #[test]
    fn strings_are_gc_objects() {
        // A string literal creates a real heap object with STR_TAG.
        let prog = compile_golike_program("func main() { let s = \"hi\"\nprint(s) }").unwrap();
        let mut it = Interp::new(100_000);
        let id = it.spawn_program("g", GcPolicy::MarkSweep, prog);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["hi".to_string()]);
        assert_eq!(it.rt.domains[it.execs[id].dom].heap.live_count(), 1, "one string object on the heap");
    }

    #[test]
    fn prints_strings() {
        let (n, c) = compile_golike("print(\"hello\")").unwrap();
        let mut it = Interp::new(10_000);
        let id = it.spawn("g", GcPolicy::MarkSweep, n, c);
        it.run().unwrap();
        assert_eq!(it.output(id), vec!["hello".to_string()]);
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
