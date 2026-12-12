//! **The canonical mid-end IR: SSA** (Static Single Assignment).
//!
//! This is the *single* representation every family language lowers to, and the *single*
//! thing the backends consume:
//!
//! ```text
//! language AST ──check──▶ lower() ──▶ ssa::Program ──┬─▶ ssa::Interp   (interpret)
//!                                                    ├─▶ ssa→cranelift (native, optimizable)
//!                                                    └─▶ ssa→wasm      (portable)
//! ```
//!
//! Design (the modern-compiler standard, not a stack machine):
//!   * **Virtual registers**: every instruction names its operands and its result
//!     (`r3 = add r1, r2`). No implicit operand stack — this is what makes optimization
//!     (const-fold, CSE, DCE, inline, escape analysis) *possible*.
//!   * **Basic blocks** with an explicit terminator.
//!   * **SSA form**: each register is assigned exactly once, textually. Control-flow joins
//!     are represented with **block parameters** (a phi: a jump passes the values the
//!     target block's parameters should take). This is exactly Cranelift's / LLVM's model,
//!     so lowering to either is 1:1 — no "reconstruct SSA by guessing stack heights".
//!
//! Values are dynamically typed at runtime (`SVal`) to serve the gradually/statically typed
//! family uniformly, but the IR is *explicit and structured* so a static-typed frontend can
//! annotate types and optimize strongly. Stack-machine tricks (implicit push/pop) are gone.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

/// A virtual register id.
pub type Reg = u32;
/// A basic-block id (index into `Func::blocks`).
pub type BlockId = u32;

/// Static type a register carries (drives the verifier and typed codegen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    I64,
    Bool,
    Str,
    Unit,
}

/// Binary operators (pure, register→register).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    And,
    Or,
    // unsigned integer ops (for u8/u16/u32/u64 locals)
    DivU,
    ModU,
    LtU,
    GtU,
    LeU,
    GeU,
}

impl BinOp {
    pub fn is_compare(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge | BinOp::LtU | BinOp::GtU | BinOp::LeU | BinOp::GeU)
    }
}

/// A single SSA instruction: it produces `dst` (except the terminators live in `Term`).
#[derive(Clone, Debug, PartialEq)]
pub enum Inst {
    /// `dst = const i64`
    I64(Reg, i64),
    /// `dst = const bool`
    Bool(Reg, bool),
    /// `dst = const str`
    Str(Reg, String),
    /// `dst = a <op> b`
    Bin(Reg, BinOp, Reg, Reg),
    /// `dst = -a`
    Neg(Reg, Reg),
    /// `dst = !a`
    Not(Reg, Reg),
    /// `dst = copy a`
    Copy(Reg, Reg),
    /// `dst = builtin b(args)`
    Builtin(Reg, crate::ir::B, Vec<Reg>),
    /// `dst = call func(args)`
    Call(Reg, u16, Vec<Reg>),
    /// `dst = extern fn(args…)` — call a function by NAME that is resolved by the linker
    /// (e.g. a Flint-written stdlib module imported into any family language). After linking
    /// these become ordinary `Call`s; an unresolved name is a link error.
    CallExtern(Reg, String, Vec<Reg>),
    /// `send(to_domain, value)` — deliver `value` to another domain's Nodule mailbox.
    SendMsgTo(Reg, Reg),
    /// `dst = recv()` — take a message from this domain's Nodule mailbox (blocks if empty).
    RecvMsg(Reg),
    /// `dst = new aggregate [vals…]` (struct: by field index; array: by element)
    NewAgg(Reg, Vec<Reg>),
    /// `dst = agg[idx]`  (struct field / array element; out-of-range yields unit)
    AggGet(Reg, Reg, Reg),
    /// `agg[idx] = val` (functional update; produces a NEW aggregate in `dst`)
    AggSet(Reg, Reg, Reg, Reg),
    /// `dst = new record {name: val, …}` (named fields; object/struct)
    NewRec(Reg, Vec<(String, Reg)>),
    /// `dst = rec.name`  (field read; missing → unit)
    FieldGet(Reg, Reg, String),
    /// `dst = rec with .name = val` (functional update; new record)
    FieldSet(Reg, Reg, String, Reg),
    /// `dst = closure` — a first-class function value: a lifted top-level function `func`
    /// plus its captured environment (reg values). Enables first-class functions (lambdas).
    MakeClosure(Reg, u16, Vec<Reg>),
    /// `dst = f(arg)` — call a closure value.
    CallInd(Reg, Reg, Reg),
    /// `dst = f(a, b)` — call a 2-argument closure (fold/zip-style); caps first.
    CallInd2(Reg, Reg, Reg, Reg),
    /// `dst = f(args...)` — call a closure with any number of arguments (caps first).
    /// The general first-class-function apply used by language-level function values.
    Apply(Reg, Reg, Vec<Reg>),
    /// `dst = thunk` — a lazy, memoized suspended computation: function `func` applied to
    /// captured env values (evaluated on `Force`, at most once). Call-by-need.
    MakeThunk(Reg, u16, Vec<Reg>),
    /// `dst = force(thunk)` — evaluate a thunk (memoized); identity on non-thunks.
    Force(Reg, Reg),
    /// `dst = new ref cell holding val` (mutable reference; identity semantics).
    RefNew(Reg, Reg),
    /// `dst = *cell` (read the referenced value).
    RefGet(Reg, Reg),
    /// `*cell = val` (mutate the cell in place; no result register).
    RefSet(Reg, Reg),
    /// Numeric-array operation producing `dst`: see [`ArrOp`].
    ArrOp(Reg, ArrOp, Vec<Reg>),
    /// `dst = new object` with named fields initialised to `0` (identity; mutable fields).
    /// `id` is the object's stable display number.
    NewObj(Reg, Vec<String>),
    /// `dst = obj.name` (identity object field read; missing → 0).
    ObjGet(Reg, Reg, String),
    /// `obj.name = val` (in-place mutable field write; no result register).
    ObjSet(Reg, String, Reg),
    /// Release one strong reference to an identity object (ARC decrement). At zero the object
    /// becomes non-live. Used to model scope-exit deinit / `live=` observability.
    ObjRelease(Reg),
    /// Mark an object as a GC root (kept live across a minor collection).
    ObjRoot(Reg),
    /// Enqueue a closure value as a microtask (event-loop scheduling).
    Schedule(Reg),
    /// Enqueue a tagged message `(tag, val)` into the actor mailbox (tag is a str reg).
    SendMsg(Reg, Reg),
    /// `dst = recv {tag}` — pop the first message whose tag == `tag` (selective); if none,
    /// push the sentinel int 0 and a bool 0 (found). We instead return the value and a found
    /// flag via two regs? Keep simple: dst = tagged-int value, tag-match first; miss => 0.
    RecvTag(Reg, Reg),
    /// `dst = recv` (any) — pop the most recent message value (or 0 if empty).
    RecvAny(Reg),
    /// Persistent-collection operation producing `dst`: see [`MapKind`].
    MapOp(Reg, MapKind, Vec<Reg>),
    /// Dynamic list/dict op (Opal containers): see [`CollOp`].
    CollOp(Reg, CollOp, Vec<Reg>),
    /// `dst = host.syscall(nr, a, b, c, d, e, f)` — a real OS syscall on native, or a host
    /// stub in the interpreter. Powers Flint's `syscall(...)`/mmap-based runtime.
    Syscall(Reg, Vec<Reg>),
    /// `dst = load_i64(addr)` — read 8 bytes of host memory at `addr`.
    MemLoad(Reg, Reg),
    /// `store_i64(addr, val)` — write 8 bytes of host memory at `addr`.
    MemStore(Reg, Reg),
    /// `dst = alloc(nfields)` — allocate a memory-backed object: `nfields` zeroed i64 slots
    /// in host memory; `dst = base address`. Enables addressable struct fields (`&s.f`).
    MemAlloc(Reg, u32),
    /// `dst = atomic op(args…)` — see [`AtomicOp`]. Interpreter performs a plain
    /// read-modify-write (single-threaded); native does a real locked atomic.
    AtomicOp(Reg, AtomicOp, Vec<Reg>),
    /// `dst = &func` — the absolute code address of function `idx` (for fibers / `faddr_of`).
    FnAddr(Reg, u16),
    /// `ctx_switch(&save_slot, next_sp)` — save callee-saved regs + rsp into `save_slot`,
    /// switch to `next_sp`, restore (fiber context switch). No result.
    CtxSwitch(Reg, Reg),
    /// Growable i64 vector ops (stack-IR Vec*): see [`VecOp`].
    VecOp(Reg, VecOp, Vec<Reg>),
    /// `dst = byte_len(s)` (stack-ir StrLen).
    StrLenBytes(Reg, Reg),
    /// `dst = char_count(s)` (stack-ir StrCharCount).
    StrCharCount(Reg, Reg),
    /// `dst = ty_tag(v)` — a runtime type tag for multiple dispatch: 0=Int, 1=Bool,
    /// 2=Array/other. Enables the Julia-style method selection Tourmaline needs.
    TyOf(Reg, Reg),
    /// Allocate a locals array of `n` value cells; `dst = base index` (into the cell arena).
    LocalAlloc(Reg, u16),
    /// `dst = locals[base + idx]` (any SVal; idx is a register).
    LocalGet(Reg, Reg, Reg),
    /// `locals[base + idx] = val` (any SVal; no result).
    LocalSet(Reg, Reg, Reg),
    /// `dst = null` — the null/absent value (distinct from Int(0)).
    Null(Reg),
    /// `print a` (no result)
    Print(Reg),
    /// `dst = gen_new(func, args…)` — create a suspended generator (coroutine) over `func`.
    GenNew(Reg, u16, Vec<Reg>),
    /// `gen_step(gen)` — resume the generator to its next `Yield`. Sets `value` to the
    /// yielded value (or 0) and `found` to 1 if a value was yielded, 0 when exhausted.
    GenStep(Reg, Reg, Reg),
    /// Suspend the current generator, yielding `val` (only valid inside a generator).
    Yield(Reg),
    /// `dst = spawn(func, args…)` — schedule a task; pushes its handle.
    SpawnTask(Reg, u16, Vec<Reg>),
    /// `dst = await(handle)` — run the task to completion, pushing its result.
    Await(Reg, Reg),
    /// `dst = spawn_dyn(fidx_reg, args…)` — schedule the function whose index is the runtime
    /// value in `fidx_reg` (Opal pushes the target index as a value before `Spawn(argc)`).
    SpawnDyn(Reg, Reg, Vec<Reg>),
}

/// Growable-vector operations (the stack IR's Vec*), stored in the cell arena as `SVal::Vec`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VecOp {
    /// vec_new(cap) -> handle (cap ignored; grows dynamically)
    New,
    /// vec_push(handle, val) -> handle
    Push,
    /// vec_len(handle) -> int
    Len,
    /// vec_get(handle, idx) -> int
    Get,
    /// vec_set(handle, idx, val) -> unit
    Set,
}

/// Atomic read-modify-write operations (`&addr` based).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AtomicOp {
    /// store `val` at addr; returns `val`.
    Store,
    /// load from addr; ignores `val`.
    Load,
    /// old = *addr; *addr = old + val; returns old.
    Add,
    /// old = *addr; *addr = old - val; returns old.
    Sub,
    /// old = *addr; *addr = val; returns old.
    Xchg,
    /// if *addr == val then *addr = cmp; returns old.  (cmp passed in `val`, arg2)
    Cas,
}

/// Persistent collection ops (immutable; produce a NEW value).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MapKind {
    /// assoc(map, k, v) -> a new map with k→v (original unchanged)
    Assoc,
    /// get(map, k) -> value or 0
    Get,
    /// count(map) -> number of entries
    Count,
    /// hash-map(k0, v0, k1, v1, …) -> a map
    New,
}

/// Dynamic list/dict operations (the family's Python-like containers).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CollOp {
    /// list(v0, v1, …) -> a new list (args are the N elements)
    NewList,
    /// concat(a, b) -> a new list cell (a ++ b). Produces a mutable cell like NewList.
    Concat,
    /// dict(k0, v0, k1, v1, …) -> a new dict
    NewDict,
    /// list_get(list, idx) -> element (or unit out of range)
    ListGet,
    /// dict_get(dict, key) -> value (or unit if absent)
    DictGet,
    /// dict_set(dict, key, val) -> the dict with key=val (mutates in place, returns it)
    DictSet,
    /// len(coll) -> element/entry count
    Len,
    /// slice(coll, start, end) -> a sub-list/sub-string (negative indices from the end)
    Slice,
    /// dict_get_or(dict, key, default) -> value or default
    DictGetOr,
}
#[derive(Clone, Debug, PartialEq)]
pub enum ArrOp {
    /// zeros(d0, d1, …) — a fresh array of the given shape.
    Zeros,
    /// a[i, j, …] — element read (1-based).
    Index,
    /// a[i, j, …] = v — in-place element write (cell-free: mutates the array value).
    Set,
    /// sum(a) — sum of the flat data.
    Sum,
    /// a .op b — element-wise broadcast (scalar or same-shape array); `op` selects the binop.
    Bcast(BinOp),
}

impl Inst {
    /// The register this instruction defines, if any.
    pub fn dst(&self) -> Option<Reg> {
        match self {
            Inst::Print(_) => None,
            Inst::NewAgg(r, _) | Inst::AggGet(r, _, _) | Inst::AggSet(r, _, _, _) => Some(*r),
            Inst::NewRec(r, _) | Inst::FieldGet(r, _, _) | Inst::FieldSet(r, _, _, _) => Some(*r),
            Inst::MakeClosure(r, _, _) | Inst::CallInd(r, _, _) | Inst::CallInd2(r, _, _, _) | Inst::Apply(r, _, _) => Some(*r),
            Inst::MakeThunk(r, _, _) | Inst::Force(r, _) => Some(*r),
            Inst::RefNew(r, _) | Inst::RefGet(r, _) => Some(*r),
            Inst::RefSet(_, _) => None,
            Inst::ArrOp(r, _, _) => Some(*r),
            Inst::NewObj(r, _) | Inst::ObjGet(r, _, _) => Some(*r),
            Inst::ObjSet(_, _, _) => None,
            Inst::ObjRelease(_) => None,
            Inst::ObjRoot(_) => None,
            Inst::Schedule(_) => None,
            Inst::SendMsg(_, _) => None,
            Inst::RecvTag(r, _) => Some(*r),
            Inst::RecvAny(r) => Some(*r),
            Inst::MapOp(r, _, _) | Inst::CollOp(r, _, _) => Some(*r),
            Inst::Syscall(r, _) | Inst::MemLoad(r, _) | Inst::MemAlloc(r, _) | Inst::AtomicOp(r, _, _) | Inst::FnAddr(r, _) | Inst::VecOp(r, _, _) | Inst::StrLenBytes(r, _) | Inst::StrCharCount(r, _) | Inst::TyOf(r, _) | Inst::LocalAlloc(r, _) | Inst::LocalGet(r, _, _) => Some(*r),
            Inst::LocalSet(_, _, _) => None,
            Inst::MemStore(_, _) | Inst::CtxSwitch(_, _) => None,
            Inst::I64(r, _) | Inst::Bool(r, _) | Inst::Str(r, _) | Inst::Null(r)
            | Inst::Bin(r, _, _, _) | Inst::Neg(r, _) | Inst::Not(r, _)
            | Inst::Copy(r, _) | Inst::Builtin(r, _, _) | Inst::Call(r, _, _) | Inst::CallExtern(r, _, _) | Inst::RecvMsg(r) => Some(*r),
            Inst::SendMsgTo(_, _) => None,
            Inst::Yield(_) => None,
            Inst::GenNew(r, _, _) | Inst::SpawnTask(r, _, _) | Inst::Await(r, _) => Some(*r),
            Inst::GenStep(v, _, _) => Some(*v),
            Inst::SpawnDyn(r, _, _) => Some(*r),
        }
    }
}

/// Block terminator (control flow).
#[derive(Clone, Debug, PartialEq)]
pub enum Term {
    /// Unconditional jump; `args` bind the destination block's parameters.
    Jmp(BlockId, Vec<Reg>),
    /// If `cond` then jump `t` (with args) else jump `f` (with args).
    Br(Reg, BlockId, Vec<Reg>, BlockId, Vec<Reg>),
    /// Return `reg`.
    Ret(Reg),
    /// End of the entry function (program halt); value is ignored.
    Halt,
}

/// A basic block: parameters (phi inputs), straight-line instructions, a terminator.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Block parameters — the SSA phi. A jump into this block supplies their values.
    pub params: Vec<Reg>,
    pub insts: Vec<Inst>,
    pub term: Term,
}

/// A function in SSA form. `blocks[0]` is the entry (its `params` are the function params).
#[derive(Clone, Debug, PartialEq)]
pub struct Func {
    pub name: String,
    pub blocks: Vec<Block>,
    /// Static type of every register (indexed by `Reg`); length == number of registers.
    pub types: Vec<Ty>,
}

impl Func {
    pub fn nregs(&self) -> usize {
        self.types.len()
    }
}

/// A whole program: functions (index 0 = entry/main).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    pub funcs: Vec<Func>,
}

impl Program {
    pub fn find(&self, name: &str) -> Option<u16> {
        self.funcs.iter().position(|f| f.name == name).map(|i| i as u16)
    }

    /// **Link** another SSA program (typically a Flint-written stdlib module) into this one.
    /// Every function of `module` is added under `format!("{prefix}{}", f.name)` (so its
    /// internal calls stay consistent), then all `CallExtern(name, …)` in BOTH this program
    /// and the module are rewritten to plain `Call` (by name) or, for qualified names, to the
    /// mangled local index. This is the SSA-level equivalent of `--import` and makes any
    /// family language able to reuse a Flint module regardless of its own calling convention.
    pub fn link(&mut self, prefix: &str, module: Program) -> Result<(), String> {
        // Append the module's functions (names mangled by the prefix). Their INTERNAL
        // Call/MakeClosure/FnAddr targets are program-relative, so shift them by `base`.
        let base = self.funcs.len() as u16;
        for mut f in module.funcs {
            f.name = alloc::format!("{}{}", prefix, f.name);
            for b in &mut f.blocks {
                for ins in &mut b.insts {
                    match ins {
                        Inst::Call(_, t, _) | Inst::MakeClosure(_, t, _) | Inst::FnAddr(_, t) => *t += base,
                        _ => {}
                    }
                }
            }
            self.funcs.push(f);
        }
        // Build a fresh name->index map and rewrite every Call/CallExtern to an index.
        let name_to_idx: alloc::collections::BTreeMap<String, u16> =
            self.funcs.iter().enumerate().map(|(i, f)| (f.name.clone(), i as u16)).collect();
        for f in &mut self.funcs {
            for b in &mut f.blocks {
                for ins in &mut b.insts {
                    if let Inst::CallExtern(dst, name, args) = ins.clone() {
                        // Try the exact name (host already-qualified), else the mangled module one.
                        let target = name_to_idx.get(&name)
                            .or_else(|| name_to_idx.get(&alloc::format!("{}{}", prefix, name)))
                            .copied();
                        match target {
                            Some(t) => { *ins = Inst::Call(dst, t, args); }
                            None => return Err(alloc::format!("unresolved extern fn `{}`", name)),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Convenience: link and return a new program (host + one module).
    pub fn linked_with(mut self, prefix: &str, module: Program) -> Result<Program, String> {
        self.link(prefix, module)?;
        Ok(self)
    }
}

// =====================================================================================
// Interpreter (the reference semantics for the SSA IR)
// =====================================================================================

/// A runtime value. Dynamic to serve the whole family; typed frontends just use one variant.
#[derive(Clone, Debug, PartialEq)]
pub enum SVal {
    Int(i64),
    Bool(bool),
    Str(String),
    /// An aggregate: struct (fields by index) or array (elements). Value semantics.
    Agg(alloc::vec::Vec<SVal>),
    /// A named record (object): field name -> value. Value semantics; prints `{k: v, …}`.
    Rec(alloc::vec::Vec<(String, SVal)>),
    /// `Result<T,E>`: the family error channel. `ok` picks success/failure payload.
    /// Prints `Ok(v)` / `Err(v)`.
    Res { ok: bool, payload: alloc::boxed::Box<SVal> },
    /// A first-class function value: lifted top-level function index + captured env values.
    Clo(u16, alloc::vec::Vec<SVal>),
    /// A lazy suspended computation: lifted function index + captured env values; evaluated
    /// by `Force` (call-by-need semantics for the purposes of not evaluating unused args).
    Thunk(u16, alloc::vec::Vec<SVal>),
    /// A mutable cell: an index into the interpreter's cell arena (identity semantics).
    Cell(usize),
    /// An n-dimensional integer array: shape + flat row-major data. Prints `[a b c]` (1-D)
    /// or `[[..], [..]]` (2-D) — the numeric-array value type.
    Arr { shape: alloc::vec::Vec<usize>, data: alloc::vec::Vec<i64> },
    /// An identity object (class instance): index into the interpreter's object arena.
    Obj(usize),
    /// A received message: `Some((tag, value))` shows as `tag=value`, `None` shows as `none`.
    Msg(Option<(String, i64)>),
    /// A persistent association map (ordered key→value); prints `{k v, k v}`.
    Map(alloc::vec::Vec<(i64, i64)>),
    /// A persisted i64 vector; prints `[a b c]`.
    Vec(alloc::vec::Vec<i64>),
    /// A dynamic list of arbitrary values (Opal list). Prints `[a, b, c]`.
    List(alloc::vec::Vec<SVal>),
    /// A dynamic dict of arbitrary key/value pairs (Opal dict). Prints `{k: v, ...}`.
    Dict(alloc::vec::Vec<(SVal, SVal)>),
    /// An immutable tuple (Opal `(a, b, …)`); distinct from a list for display/equality.
    Tuple(alloc::vec::Vec<SVal>),
    Unit,
}

impl SVal {
    pub fn truthy(&self) -> bool {
        match self {
            SVal::Bool(b) => *b,
            SVal::Int(i) => *i != 0,
            SVal::Str(s) => !s.is_empty(),
            SVal::Agg(v) => !v.is_empty(),
            SVal::Rec(v) => !v.is_empty(),
            SVal::Res { .. } => true,
            SVal::Clo(..) => true,
            SVal::Thunk(..) => true,
            SVal::Cell(_) => true,
            SVal::Arr { data, .. } => !data.is_empty(),
            SVal::Obj(_) => true,
            SVal::Msg(m) => m.is_some(),
            SVal::Map(m) => !m.is_empty(),
            SVal::Vec(v) => !v.is_empty(),
            SVal::List(v) => !v.is_empty(),
            SVal::Dict(v) => !v.is_empty(),
            SVal::Tuple(v) => !v.is_empty(),
            SVal::Unit => false,
        }
    }
    fn as_int(&self) -> Result<i64, String> {
        match self {
            SVal::Int(i) => Ok(*i),
            SVal::Bool(b) => Ok(if *b { 1 } else { 0 }),
            _ => Err("expected integer".into()),
        }
    }
    fn show(&self) -> String {
        match self {
            SVal::Int(i) => alloc::format!("{}", i),
            SVal::Bool(b) => String::from(if *b { "true" } else { "false" }),
            SVal::Str(s) => s.clone(),
            SVal::Agg(_) => String::from("[]"),
            SVal::Rec(fields) => {
                // sorted-by-key, matching Mica's map rendering `{k: v, …}`
                let mut sorted: alloc::vec::Vec<&(String, SVal)> = fields.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                let mut s = String::from("{");
                for (i, (k, v)) in sorted.iter().enumerate() {
                    if i > 0 { s.push_str(", "); }
                    s.push_str(k);
                    s.push_str(": ");
                    s.push_str(&v.show());
                }
                s.push('}');
                s
            }
            SVal::Res { ok, payload } => {
                let tag = if *ok { "Ok(" } else { "Err(" };
                let mut s = String::from(tag);
                s.push_str(&payload.show());
                s.push(')');
                s
            }
            SVal::Clo(..) => String::from("<closure>"),
            SVal::Thunk(..) => String::from("<thunk>"),
            SVal::Cell(_) => String::from("<cell>"),
            SVal::Arr { shape, data } => {
                // match Tourmaline: 1-D `[a b c]`, 2-D `[[..], [..]]`
                if shape.len() == 1 {
                    let parts: alloc::vec::Vec<String> = data.iter().map(|x| alloc::format!("{}", x)).collect();
                    alloc::format!("[{}]", parts.join(" "))
                } else if shape.len() == 2 {
                    let cols = shape[1];
                    let mut rows = alloc::vec::Vec::new();
                    let mut r = 0;
                    while r * cols < data.len() {
                        let row: alloc::vec::Vec<String> = data[r*cols..core::cmp::min((r+1)*cols, data.len())].iter().map(|x| alloc::format!("{}", x)).collect();
                        rows.push(alloc::format!("[{}]", row.join(" ")));
                        r += 1;
                    }
                    alloc::format!("[{}]", rows.join(", "))
                } else {
                    let parts: alloc::vec::Vec<String> = data.iter().map(|x| alloc::format!("{}", x)).collect();
                    alloc::format!("[{}]", parts.join(" "))
                }
            }
            SVal::Obj(i) => alloc::format!("obj#{}", i),
            SVal::Msg(Some((tag, val))) => alloc::format!("{}={}", tag, val),
            SVal::Msg(None) => String::from("none"),
            SVal::Map(m) => {
                let parts: alloc::vec::Vec<String> = m.iter().map(|(k, v)| alloc::format!("{} {}", k, v)).collect();
                alloc::format!("{{{}}}", parts.join(", "))
            }
            SVal::Vec(vs) => {
                let parts: alloc::vec::Vec<String> = vs.iter().map(|x| alloc::format!("{}", x)).collect();
                alloc::format!("[{}]", parts.join(" "))
            }
            SVal::List(xs) => {
                let parts: alloc::vec::Vec<String> = xs.iter().map(|x| x.show()).collect();
                alloc::format!("[{}]", parts.join(", "))
            }
            SVal::Dict(kv) => {
                let parts: alloc::vec::Vec<String> = kv.iter().map(|(k, v)| alloc::format!("{}: {}", k.show(), v.show())).collect();
                alloc::format!("{{{}}}", parts.join(", "))
            }
            SVal::Tuple(xs) => {
                let parts: alloc::vec::Vec<String> = xs.iter().map(|x| x.show()).collect();
                if parts.len() == 1 { alloc::format!("({},)", parts[0]) } else { alloc::format!("({})", parts.join(", ")) }
            }
            SVal::Unit => String::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SsaError {
    BadReg(Reg),
    BadBlock(BlockId),
    Type(String),
    DivZero,
    Arity(String),
    Msg(String),
    /// A domain blocked on an empty mailbox; the scheduler must resume it later.
    Yield,
}

impl core::fmt::Display for SsaError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SsaError::BadReg(r) => write!(f, "bad reg {}", r),
            SsaError::BadBlock(b) => write!(f, "bad block {}", b),
            SsaError::Type(m) => write!(f, "type: {}", m),
            SsaError::DivZero => write!(f, "division by zero"),
            SsaError::Arity(m) => write!(f, "arity: {}", m),
            SsaError::Msg(m) => write!(f, "{}", m),
            SsaError::Yield => write!(f, "yield (blocked on recv)"),
        }
    }
}

impl From<String> for SsaError {
    fn from(m: String) -> Self {
        SsaError::Msg(m)
    }
}

/// Maximum instructions executed (deterministic termination).
pub struct Interp {
    pub output: Vec<String>,
    budget: u64,
    cells: Vec<SVal>,
    objs: Vec<alloc::vec::Vec<(String, SVal)>>,
    obj_live: Vec<bool>,
    /// Object generation: false = young, true = old (promoted). For generational GC.
    obj_old: Vec<bool>,
    /// Objects reachable from live envs (roots) — survive a minor collection.
    obj_roots: Vec<bool>,
    /// Pending microtasks (scheduled closure bodies), as (func, captured env).
    microtasks: alloc::vec::Vec<SVal>,
    /// Actor mailbox: messages as (tag, value).
    mailbox: alloc::vec::Vec<(String, i64)>,
    /// Host memory for syscall/mmap-based runtimes (addresses are indices into this Vec).
    mem: alloc::vec::Vec<u8>,
    /// When hosting a domain inside a shared `Nodule` (EarthVm): the domain id, and a raw
    /// pointer to the Nodule so `send`/`recv` reach other domains' mailboxes.
    pub domain: Option<usize>,
    pub nodule: Option<*mut crate::nodule::Nodule>,
    /// Suspended generators/tasks (coroutines): each holds a paused SSA activation.
    tasks: alloc::vec::Vec<Task>,
    /// Optional network host (Opal net_* builtins). None = no network.
    pub host: Option<alloc::boxed::Box<dyn crate::opal::Host>>,
}

/// A resumable activation of an SSA function (a generator/coroutine). Running it to a
/// `Yield` suspends here, capturing `regs` and the current block so it can resume later.
struct Task {
    func: u16,
    regs: alloc::vec::Vec<SVal>,
    cur: BlockId,
    /// Next instruction index within `cur` to execute (resume point after a `Yield`).
    pc: usize,
    started: bool,
    done: bool,
    /// value passed out by the last `Yield`, and the value passed back in on resume.
    yielded: Option<SVal>,
    result: SVal,
}

impl Interp {
    pub fn new(budget: u64) -> Self {
        Interp { output: Vec::new(), budget, cells: Vec::new(), objs: Vec::new(), obj_live: Vec::new(), obj_old: Vec::new(), obj_roots: Vec::new(), microtasks: Vec::new(), mailbox: Vec::new(), mem: alloc::vec::Vec::new(), domain: None, nodule: None, tasks: Vec::new(), host: None }
    }
    /// Recursively replace cell references with their backing values (so prints/builtins see
    /// real nested lists/dicts rather than `Cell` handles).
    fn deep_resolve(&self, v: &SVal) -> SVal {
        match v {
            SVal::Cell(i) => self.cells.get(*i).map(|x| self.deep_resolve(x)).unwrap_or(SVal::Unit),
            SVal::List(vs) => SVal::List(vs.iter().map(|x| self.deep_resolve(x)).collect()),
            // A numeric vec (Gorn `vec(n)` arrays are cell-backed SVal::Vec) presents to collection
            // builtins (Sum/Contains/MinList/Join/...) as a list of Ints, so the same builtins work
            // for both representation styles.
            SVal::Vec(vs) => SVal::List(vs.iter().map(|x| SVal::Int(*x)).collect()),
            SVal::Tuple(vs) => SVal::Tuple(vs.iter().map(|x| self.deep_resolve(x)).collect()),
            SVal::Dict(kv) => SVal::Dict(kv.iter().map(|(k, val)| (self.deep_resolve(k), self.deep_resolve(val))).collect()),
            other => other.clone(),
        }
    }

    /// Number of live identity objects (for ARC-style observability).
    pub fn live_objects(&self) -> usize {
        self.obj_live.iter().filter(|b| **b).count()
    }
    /// Live young / old object counts (generational GC observability).
    pub fn young_live(&self) -> usize {
        (0..self.obj_live.len()).filter(|&i| self.obj_live[i] && !self.obj_old[i]).count()
    }
    pub fn old_live(&self) -> usize {
        (0..self.obj_live.len()).filter(|&i| self.obj_live[i] && self.obj_old[i]).count()
    }
    /// Minor collection: promote rooted young objects to old, reclaim unrooted young.
    pub fn collect_minor(&mut self) {
        for i in 0..self.obj_live.len() {
            if self.obj_live[i] && !self.obj_old[i] {
                if self.obj_roots.get(i).copied().unwrap_or(false) {
                    self.obj_old[i] = true; // promote survivor
                } else {
                    self.obj_live[i] = false; // reclaim garbage
                }
            }
        }
    }
    /// Drain the microtask queue (FIFO), giving the event loop its microtask phase.
    pub fn drain_microtasks(&mut self, prog: &Program) -> Result<(), SsaError> {
        while !self.microtasks.is_empty() {
            let task = self.microtasks.remove(0);
            if let SVal::Clo(fi, caps) = task {
                self.call(prog, fi, &caps)?;
            }
        }
        Ok(())
    }

    /// Run a whole program (entry = func 0, called with no args). Returns printed output.
    pub fn run_program(prog: &Program) -> Result<Vec<String>, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.call(prog, 0, &[])?;
        Ok(it.output)
    }

    /// Run an Opal program. Output uses the SAME value display as every other language
    /// (`true`/`false`, `[a, b]`, `{k: v}`) — EarthVm has one display convention.
    pub fn run_program_opal(prog: &Program) -> Result<Vec<String>, SsaError> {
        Interp::run_program(prog)
    }

    /// Run a program with a network host attached (net_* builtins). Universal display.
    pub fn run_program_opal_host(
        prog: &Program,
        host: alloc::boxed::Box<dyn crate::opal::Host>,
    ) -> Result<Vec<String>, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.host = Some(host);
        it.call(prog, 0, &[])?;
        Ok(it.output)
    }

    /// Run a program and return the interpreter (for runtime observability like live objects).
    pub fn run_program_full(prog: &Program) -> Result<Interp, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.call(prog, 0, &[])?;
        Ok(it)
    }

    /// Like `run_program_full`, but drains the microtask queue (event loop) after main and
    /// runs a minor GC — the model Amber's `scheduleMicrotask` + generational GC relies on.
    pub fn run_program_eventloop(prog: &Program) -> Result<Interp, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.call(prog, 0, &[])?;
        it.drain_microtasks(prog)?;
        it.collect_minor();
        Ok(it)
    }

    /// Run `prog` and append everything it prints to `nod` domain `dom`'s output. This is
    /// how the SSA interpreter hosts a domain inside a shared `Nodule` (EarthVm): the heap
    /// is shared, output is captured per-domain.
    pub fn run_program_into(prog: &Program, nod: &mut crate::nodule::Nodule, dom: usize) -> Result<(), SsaError> {
        let out = Interp::run_program(prog)?;
        for line in out { nod.emit(dom, line); }
        Ok(())
    }

    /// Run several SSA programs as concurrent domains over ONE shared `Nodule`, cooperatively
    /// (a domain that `recv`s an empty mailbox yields and is retried after others run). This
    /// is the SSA multi-domain scheduler (EarthVm): messaging + per-domain output, no stack VM.
    pub fn run_domains(progs: &[Program], nod: &mut crate::nodule::Nodule, doms: &[usize]) -> Result<(), SsaError> {
        if progs.len() != doms.len() { return Err(SsaError::Msg("domain count mismatch".into())); }
        // One resumable interpreter per domain.
        let mut interps: alloc::vec::Vec<Interp> = progs.iter().map(|p| {
            let mut it = Interp::new(20_000_000);
            it.domain = Some(0); // set per-domain below
            let _ = p;
            it
        }).collect();
        for (i, it) in interps.iter_mut().enumerate() {
            it.domain = Some(doms[i]);
            it.nodule = Some(nod as *mut crate::nodule::Nodule);
        }
        // Each domain's program is either fresh or resumes from a saved state. We model the
        // resumable state as (program, fidx, args, regs, cur-block) — but our Interp::call is
        // not resumable; instead we re-run from the top each time a domain unblocks, capturing
        // output idempotently by only replaying up to the first Yield. To keep it simple and
        // correct for the demo subset, we use a per-domain "already printed" cursor.
        let mut done = alloc::vec![false; progs.len()];
        let mut printed: alloc::vec::Vec<usize> = alloc::vec![0; progs.len()];
        let mut guard = 0u32;
        loop {
            guard += 1;
            if guard > 200_000 { return Err(SsaError::Msg("scheduler did not converge".into())); }
            let mut any_progress = false;
            for i in 0..progs.len() {
                if done[i] { continue; }
                // Re-run domain i from the beginning; the shared Nodule holds its mailbox, so
                // messages already delivered persist. We emit only NEW lines past `printed[i]`.
                let prog = &progs[i];
                let mut it = Interp::new(20_000_000);
                it.domain = Some(doms[i]);
                it.nodule = Some(nod as *mut crate::nodule::Nodule);
                match it.run_collect(prog) {
                    Ok(lines) => {
                        for line in lines.iter().skip(printed[i]) { nod.emit(doms[i], line.clone()); printed[i] += 1; }
                        done[i] = true;
                        any_progress = true;
                    }
                    Err(SsaError::Yield) => { /* blocked on recv; retried after others */ }
                    Err(e) => return Err(e),
                }
            }
            if done.iter().all(|d| *d) { break; }
            if !any_progress {
                // no domain could make progress and none finished -> deadlock
                return Err(SsaError::Msg("deadlock: all domains blocked on empty mailboxes".into()));
            }
        }
        Ok(())
    }

    /// Run `prog` in a FRESH interpreter context but sharing this Interp's domain/nodule
    /// binding is not possible (re-run semantics), so this builds its own and returns output.
    fn run_collect(&mut self, prog: &Program) -> Result<Vec<String>, SsaError> {
        self.budget = 20_000_000;
        self.call(prog, 0, &[])?;
        Ok(self.output.clone())
    }

    /// Run a program and return `(printed output, entry return value as i64)`.
    pub fn run_program_ret(prog: &Program) -> Result<(Vec<String>, i64), SsaError> {
        let mut it = Interp::new(50_000_000);
        let v = it.call(prog, 0, &[])?;
        let r = match v { SVal::Int(i) => i, SVal::Bool(b) => if b { 1 } else { 0 }, _ => 0 };
        Ok((it.output, r))
    }

    /// Run a program on the event loop: main, then drain microtasks, then a minor GC.
    /// Returns the interpreter so the caller can read young/old generation counts.
    pub fn run_event_loop(prog: &Program) -> Result<Interp, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.call(prog, 0, &[])?;
        it.drain_microtasks(prog)?;
        it.collect_minor();
        Ok(it)
    }

    fn call(&mut self, prog: &Program, fidx: u16, args: &[SVal]) -> Result<SVal, SsaError> {
        let f = prog.funcs.get(fidx as usize).ok_or(SsaError::BadBlock(fidx as u32))?;
        let mut regs: Vec<SVal> = alloc::vec![SVal::Unit; f.nregs()];
        let entry = f.blocks.get(0).ok_or(SsaError::BadBlock(0))?;
        for (i, p) in entry.params.iter().enumerate() {
            let a = args.get(i).cloned().unwrap_or(SVal::Int(0));
            self.set(&mut regs, *p, a)?;
        }
        let mut cur: BlockId = 0;
        loop {
            if self.budget == 0 {
                return Err(SsaError::Msg("step budget exhausted".into()));
            }
            self.budget -= 1;
            let blk = f.blocks.get(cur as usize).ok_or(SsaError::BadBlock(cur))?;
            for ins in &blk.insts {
                self.exec_inst(prog, &mut regs, ins)?;
            }
            match &blk.term {
                Term::Jmp(t, a) => {
                    self.bind_params(f, &mut regs, *t, a)?;
                    cur = *t;
                }
                Term::Br(c, t, ta, fblk, fa) => {
                    let cv = self.get(&regs, *c)?;
                    let (dst, dargs) = if cv.truthy() { (*t, ta) } else { (*fblk, fa) };
                    self.bind_params(f, &mut regs, dst, dargs)?;
                    cur = dst;
                }
                Term::Ret(r) => return self.get(&regs, *r).cloned(),
                Term::Halt => {
                    return Ok(regs.last().cloned().unwrap_or(SVal::Unit));
                }
            }
        }
    }

    /// Create a suspended generator over `fidx` with `args` (seed the entry params). Returns
    /// the task handle (index into `self.tasks`).
    fn start_task(&mut self, prog: &Program, fidx: u16, args: &[SVal]) -> Result<usize, SsaError> {
        let f = prog.funcs.get(fidx as usize).ok_or(SsaError::BadBlock(fidx as u32))?;
        let mut regs: Vec<SVal> = alloc::vec![SVal::Unit; f.nregs()];
        let entry = f.blocks.get(0).ok_or(SsaError::BadBlock(0))?;
        for (i, p) in entry.params.iter().enumerate() {
            let a = args.get(i).cloned().unwrap_or(SVal::Int(0));
            self.set(&mut regs, *p, a)?;
        }
        self.tasks.push(Task { func: fidx, regs, cur: 0, pc: 0, started: false, done: false, yielded: None, result: SVal::Unit });
        Ok(self.tasks.len() - 1)
    }

    /// Resume task `tid`, running until it `Yield`s (returns `Ok(true)` with the value in
    /// `task.yielded`) or completes (returns `Ok(false)` with the result in `task.result`).
    fn resume_task(&mut self, prog: &Program, tid: usize) -> Result<bool, SsaError> {
        let func = self.tasks[tid].func;
        let mut regs = core::mem::take(&mut self.tasks[tid].regs);
        let mut cur = self.tasks[tid].cur;
        let mut pc = self.tasks[tid].pc;
        loop {
            if self.budget == 0 { self.tasks[tid].regs = regs; self.tasks[tid].cur = cur; self.tasks[tid].pc = pc; return Err(SsaError::Msg("step budget exhausted".into())); }
            self.budget -= 1;
            let f = prog.funcs.get(func as usize).ok_or(SsaError::BadBlock(func as u32))?.clone();
            let blk = f.blocks.get(cur as usize).ok_or(SsaError::BadBlock(cur))?.clone();
            while pc < blk.insts.len() {
                let ins = &blk.insts[pc];
                if let Inst::Yield(vr) = ins {
                    let v = self.get(&regs, *vr)?.clone();
                    self.tasks[tid].regs = regs;
                    self.tasks[tid].cur = cur;
                    self.tasks[tid].pc = pc + 1; // resume after the Yield
                    self.tasks[tid].started = true;
                    self.tasks[tid].yielded = Some(v);
                    return Ok(true);
                }
                self.exec_inst(prog, &mut regs, ins)?;
                pc += 1;
            }
            // end of block: follow terminator
            let next_term = blk.term.clone();
            match &next_term {
                Term::Jmp(t, a) => { self.bind_params(&f, &mut regs, *t, a)?; cur = *t; pc = 0; }
                Term::Br(c, t, ta, fblk, fa) => {
                    let cv = self.get(&regs, *c)?.clone();
                    let (dst, dargs) = if cv.truthy() { (*t, ta.clone()) } else { (*fblk, fa.clone()) };
                    self.bind_params(&f, &mut regs, dst, &dargs)?; cur = dst; pc = 0;
                }
                Term::Ret(r) => { let v = self.get(&regs, *r)?.clone(); self.tasks[tid].regs = regs; self.tasks[tid].done = true; self.tasks[tid].result = v; return Ok(false); }
                Term::Halt => { let v = regs.last().cloned().unwrap_or(SVal::Unit); self.tasks[tid].regs = regs; self.tasks[tid].done = true; self.tasks[tid].result = v; return Ok(false); }
            }
        }
    }

    fn bind_params(&self, f: &Func, regs: &mut [SVal], target: BlockId, args: &[Reg]) -> Result<(), SsaError> {
        let blk = f.blocks.get(target as usize).ok_or(SsaError::BadBlock(target))?;
        if blk.params.len() != args.len() {
            return Err(SsaError::Arity(alloc::format!(
                "block {} expects {} params, got {}",
                target, blk.params.len(), args.len()
            )));
        }
        // read all sources first (they may alias params being written)
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.get(regs, *a)?.clone());
        }
        for (p, v) in blk.params.iter().zip(vals) {
            self.set(regs, *p, v)?;
        }
        Ok(())
    }

    fn get<'a>(&self, regs: &'a [SVal], r: Reg) -> Result<&'a SVal, SsaError> {
        regs.get(r as usize).ok_or(SsaError::BadReg(r))
    }
    fn set(&self, regs: &mut [SVal], r: Reg, v: SVal) -> Result<(), SsaError> {
        match regs.get_mut(r as usize) {
            Some(slot) => {
                *slot = v;
                Ok(())
            }
            None => Err(SsaError::BadReg(r)),
        }
    }

    fn exec_inst(&mut self, prog: &Program, regs: &mut [SVal], ins: &Inst) -> Result<(), SsaError> {
        match ins {
            Inst::I64(r, v) => self.set(regs, *r, SVal::Int(*v)),
            Inst::Bool(r, v) => self.set(regs, *r, SVal::Bool(*v)),
            Inst::Str(r, s) => self.set(regs, *r, SVal::Str(s.clone())),
            Inst::Null(r) => self.set(regs, *r, SVal::Unit),
            Inst::Copy(r, a) => {
                let v = self.get(regs, *a)?.clone();
                self.set(regs, *r, v)
            }
            Inst::Neg(r, a) => {
                let v = self.get(regs, *a)?.as_int()?;
                self.set(regs, *r, SVal::Int(-v))
            }
            Inst::Not(r, a) => {
                let v = self.get(regs, *a)?.truthy();
                self.set(regs, *r, SVal::Bool(!v))
            }
            Inst::Bin(r, op, a, b) => {
                let av = self.deep_resolve(self.get(regs, *a)?);
                let bv = self.deep_resolve(self.get(regs, *b)?);
                // List concatenation must yield a fresh, MUTABLE list (a cell), so subsequent
                // index-writes on the result stick (Kotlin `a + b` returns a new list).
                if matches!(op, BinOp::Add) {
                    if let (SVal::List(x), SVal::List(y)) = (&av, &bv) {
                        let mut v = x.clone(); v.extend(y.iter().cloned());
                        self.cells.push(SVal::List(v));
                        return self.set(regs, *r, SVal::Cell(self.cells.len() - 1));
                    }
                }
                let out = eval_bin(*op, av, bv)?;
                self.set(regs, *r, out)
            }
            Inst::Builtin(r, b, args) => {
                // In-place list mutations operate on the cell-backed container directly.
                match b {
                    crate::ir::B::Append => {
                        let cv = self.get(regs, args[0])?.clone();
                        let item = self.get(regs, args[1])?.clone();
                        if let SVal::Cell(i) = &cv {
                            if let Some(SVal::List(v)) = self.cells.get_mut(*i) { v.push(item); }
                        }
                        return self.set(regs, *r, cv);
                    }
                    crate::ir::B::Pop => {
                        let cv = self.get(regs, args[0])?.clone();
                        if let SVal::Cell(i) = &cv {
                            if let Some(SVal::List(v)) = self.cells.get_mut(*i) { let x = v.pop().unwrap_or(SVal::Unit); return self.set(regs, *r, x); }
                        }
                        return self.set(regs, *r, SVal::Unit);
                    }
                    // DictPop: mutate the dict cell (remove key), return value or default.
                    crate::ir::B::DictPop => {
                        let cv = self.get(regs, args[0])?.clone();
                        let key = self.get(regs, args[1])?.clone();
                        let dflt = if args.len() > 2 { Some(self.get(regs, args[2])?.clone()) } else { None };
                        let mut found: Option<SVal> = None;
                        if let SVal::Cell(i) = &cv {
                            if let Some(SVal::Dict(d)) = self.cells.get_mut(*i) {
                                if let Some(pos) = d.iter().position(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal) { found = Some(d.remove(pos).1); }
                            }
                        }
                        if found.is_none() && dflt.is_none() { return Err(SsaError::Msg("pop key missing".into())); }
                        return self.set(regs, *r, found.or(dflt).unwrap_or(SVal::Unit));
                    }
                    // SetAdd: mutate the list cell (dedup by value).
                    crate::ir::B::SetAdd => {
                        let cv = self.get(regs, args[0])?.clone();
                        let item = self.get(regs, args[1])?.clone();
                        if let SVal::Cell(i) = &cv {
                            if let Some(SVal::List(v)) = self.cells.get_mut(*i) {
                                if !v.iter().any(|x| cmp_vals(x, &item) == core::cmp::Ordering::Equal) { v.push(item.clone()); }
                            }
                        }
                        return self.set(regs, *r, cv);
                    }
                    // SetNew: a cell-backed deduped list (so .add mutates in place).
                    crate::ir::B::SetNew => {
                        let cv = self.deep_resolve(self.get(regs, args[0])?);
                        let items = match cv { SVal::List(l) | SVal::Tuple(l) => dedup(l), SVal::Dict(d) => d.into_iter().map(|(k, _)| k).collect(), other => alloc::vec![other] };
                        self.cells.push(SVal::List(items));
                        return self.set(regs, *r, SVal::Cell(self.cells.len() - 1));
                    }
                    // Network builtins route to the host (Opal net_*).
                    crate::ir::B::NetConnect => {
                        let p = self.get(regs, args[0])?.as_int()?;
                        let res = match self.host.as_mut() { Some(h) => h.net_connect(p), None => -1 };
                        return self.set(regs, *r, SVal::Res { ok: res >= 0, payload: alloc::boxed::Box::new(SVal::Int(res)) });
                    }
                    crate::ir::B::NetSend => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        let msg = self.get(regs, args[1])?.show();
                        let res = match self.host.as_mut() { Some(h) => h.net_send(fd, &msg), None => -1 };
                        return self.set(regs, *r, SVal::Res { ok: res >= 0, payload: alloc::boxed::Box::new(SVal::Int(res)) });
                    }
                    crate::ir::B::NetRecvLine => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        let line = match self.host.as_mut() { Some(h) => h.net_recv_line(fd), None => String::new() };
                        return self.set(regs, *r, SVal::Res { ok: true, payload: alloc::boxed::Box::new(SVal::Str(line)) });
                    }
                    crate::ir::B::NetClose => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        if let Some(h) = self.host.as_mut() { let _ = h.net_close(fd); }
                        return self.set(regs, *r, SVal::Int(0));
                    }
                    crate::ir::B::NetTryRecv => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        let line = match self.host.as_mut() { Some(h) => h.net_try_recv_line(fd), None => None };
                        return self.set(regs, *r, match line { Some(s) => SVal::Str(s), None => SVal::Unit });
                    }
                    // SetDefault: mutate the dict cell (insert if absent), return the value.
                    crate::ir::B::SetDefault => {
                        let cv = self.get(regs, args[0])?.clone();
                        let key = self.get(regs, args[1])?.clone();
                        let dflt = self.get(regs, args[2])?.clone();
                        let mut outv = dflt.clone();
                        if let SVal::Cell(i) = &cv {
                            if let Some(SVal::Dict(d)) = self.cells.get_mut(*i) {
                                match d.iter().find(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal) { Some((_, v)) => outv = v.clone(), None => d.push((key, dflt)) }
                            }
                        }
                        return self.set(regs, *r, outv);
                    }
                    // DictUpdate: mutate the dict cell (merge other into it).
                    crate::ir::B::DictUpdate => {
                        let cv = self.get(regs, args[0])?.clone();
                        let other = self.deep_resolve(self.get(regs, args[1])?);
                        if let SVal::Cell(i) = &cv {
                            if let Some(SVal::Dict(d)) = self.cells.get_mut(*i) {
                                if let SVal::Dict(o) = &other {
                                    for (k, v) in o { if let Some(slot) = d.iter_mut().find(|(kk, _)| cmp_vals(kk, k) == core::cmp::Ordering::Equal) { slot.1 = v.clone(); } else { d.push((k.clone(), v.clone())); } }
                                }
                            }
                        }
                        return self.set(regs, *r, cv);
                    }
                    // Copy: shallow-copy the container into a fresh cell (independent).
                    crate::ir::B::Copy => {
                        let cv = self.get(regs, args[0])?.clone();
                        let resolved = self.deep_resolve(&cv);
                        let newd = match resolved { SVal::Dict(d) => SVal::Dict(d), SVal::Tuple(t) => SVal::List(t), SVal::List(l) => SVal::List(l), other => other };
                        self.cells.push(newd);
                        return self.set(regs, *r, SVal::Cell(self.cells.len() - 1));
                    }
                    _ => {}
                }
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let v = self.get(regs, *a)?.clone();
                    vals.push(self.deep_resolve(&v));
                }
                let out = eval_builtin(*b, &vals)?;
                self.set(regs, *r, out)
            }
            Inst::CallExtern(r, name, args) => {
                let fidx = prog.find(name).ok_or_else(|| SsaError::Msg(alloc::format!("unresolved extern fn `{}`", name)))?;
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let out = self.call(prog, fidx, &vals)?;
                self.set(regs, *r, out)
            }
            Inst::SendMsgTo(to, val) => {
                let t = self.get(regs, *to)?.as_int()? as usize;
                let v = self.deep_resolve(self.get(regs, *val)?);
                if let (Some(nod_ptr), Some(me)) = (self.nodule, self.domain) {
                    // SAFETY: the scheduler sets `nodule` to a live, exclusively-owned Nodule
                    // while this domain runs (no aliasing across a single-threaded run).
                    let nod = unsafe { &mut *nod_ptr };
                    let nv = sval_to_nodule(nod, me, &v);
                    nod.send_value(me, t, nv);
                }
                Ok(())
            }
            Inst::RecvMsg(r) => {
                let got = match (self.nodule, self.domain) {
                    (Some(nod_ptr), Some(me)) => {
                        let nod = unsafe { &mut *nod_ptr };
                        let v = nod.recv(me);
                        v.map(|v| nodule_to_sval(nod, me, &v))
                    }
                    _ => None,
                };
                match got {
                    Some(v) => self.set(regs, *r, v),
                    None => Err(SsaError::Yield),
                }
            }
            Inst::Call(r, fidx, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.get(regs, *a)?.clone());
                }
                let out = self.call(prog, *fidx, &vals)?;
                self.set(regs, *r, out)
            }
            Inst::Print(a) => {
                let v = self.get(regs, *a)?.clone();
                let s = match &v {
                    SVal::Obj(i) => alloc::format!("obj#{}", i),
                    _ => self.deep_resolve(&v).show(),
                };
                self.output.push(s);
                Ok(())
            }
            Inst::NewAgg(r, vals) => {
                let mut items = Vec::with_capacity(vals.len());
                for v in vals {
                    items.push(self.get(regs, *v)?.clone());
                }
                self.set(regs, *r, SVal::Agg(items))
            }
            Inst::AggGet(r, agg, idx) => {
                let a = self.get(regs, *agg)?.clone();
                let i = self.get(regs, *idx)?.as_int()?;
                let out = match &a {
                    SVal::Agg(items) => {
                        if i >= 0 && (i as usize) < items.len() { items[i as usize].clone() } else { SVal::Unit }
                    }
                    _ => return Err(SsaError::Type("index into non-aggregate".into())),
                };
                self.set(regs, *r, out)
            }
            Inst::NewRec(r, fields) => {
                let mut items = Vec::with_capacity(fields.len());
                for (k, v) in fields {
                    items.push((k.clone(), self.get(regs, *v)?.clone()));
                }
                self.set(regs, *r, SVal::Rec(items))
            }
            Inst::FieldGet(r, rec, name) => {
                let a = self.get(regs, *rec)?.clone();
                let out = match &a {
                    SVal::Rec(fields) => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit),
                    _ => return Err(SsaError::Type("field access on non-record".into())),
                };
                self.set(regs, *r, out)
            }
            Inst::FieldSet(r, rec, name, val) => {
                let a = self.get(regs, *rec)?.clone();
                let v = self.get(regs, *val)?.clone();
                let out = match a {
                    SVal::Rec(mut fields) => {
                        match fields.iter_mut().find(|(k, _)| k == name) {
                            Some(slot) => slot.1 = v,
                            None => fields.push((name.clone(), v)),
                        }
                        SVal::Rec(fields)
                    }
                    _ => return Err(SsaError::Type("field-store on non-record".into())),
                };
                self.set(regs, *r, out)
            }
            Inst::MakeClosure(r, fi, caps) => {
                let mut captured = Vec::with_capacity(caps.len());
                for c in caps { captured.push(self.get(regs, *c)?.clone()); }
                self.set(regs, *r, SVal::Clo(*fi, captured))
            }
            Inst::CallInd(r, f, arg) => {
                let fv = self.get(regs, *f)?.clone();
                let a = self.get(regs, *arg)?.clone();
                let (fi, mut args) = match fv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    _ => return Err(SsaError::Type("apply non-closure".into())),
                };
                args.push(a);
                let out = self.call(prog, fi, &args)?;
                self.set(regs, *r, out)
            }
            Inst::CallInd2(r, f, a1, a2) => {
                let fv = self.get(regs, *f)?.clone();
                let v1 = self.get(regs, *a1)?.clone();
                let v2 = self.get(regs, *a2)?.clone();
                let (fi, mut args) = match fv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    _ => return Err(SsaError::Type("apply non-closure".into())),
                };
                args.push(v1);
                args.push(v2);
                let out = self.call(prog, fi, &args)?;
                self.set(regs, *r, out)
            }
            Inst::Apply(r, f, argexprs) => {
                let fv = self.get(regs, *f)?.clone();
                let mut vals = Vec::with_capacity(argexprs.len());
                for a in argexprs { vals.push(self.get(regs, *a)?.clone()); }
                let (fi, mut args) = match fv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    _ => return Err(SsaError::Type("apply non-closure".into())),
                };
                args.extend(vals);
                let out = self.call(prog, fi, &args)?;
                self.set(regs, *r, out)
            }
            Inst::MakeThunk(r, fi, caps) => {
                let mut captured = Vec::with_capacity(caps.len());
                for c in caps { captured.push(self.get(regs, *c)?.clone()); }
                self.set(regs, *r, SVal::Thunk(*fi, captured))
            }
            Inst::RefNew(r, v) => {
                let val = self.get(regs, *v)?.clone();
                self.cells.push(val);
                let idx = self.cells.len() - 1;
                self.set(regs, *r, SVal::Cell(idx))
            }
            Inst::RefGet(r, c) => {
                let cv = self.get(regs, *c)?.clone();
                let out = match cv {
                    SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit),
                    other => other,
                };
                self.set(regs, *r, out)
            }
            Inst::RefSet(c, v) => {
                let cv = self.get(regs, *c)?.clone();
                let val = self.get(regs, *v)?.clone();
                if let SVal::Cell(i) = cv {
                    if let Some(slot) = self.cells.get_mut(i) { *slot = val; }
                }
                Ok(())
            }
            Inst::ArrOp(r, op, args) => {
                use crate::ssa::ArrOp::*;
                let out = match op {
                    Zeros => {
                        let mut shape = Vec::with_capacity(args.len());
                        for a in args {
                            let d = self.get(regs, *a)?.as_int()?;
                            shape.push(if d < 0 { 0 } else { d as usize });
                        }
                        let n: usize = shape.iter().product();
                        self.cells.push(SVal::Arr { shape, data: alloc::vec![0; n] });
                        SVal::Cell(self.cells.len() - 1)
                    }
                    Index => {
                        // args[0] = array value, args[1..] = indices (1-based)
                        let arr = self.get(regs, args[0])?.clone();
                        let (shape, data) = match arr {
                            SVal::Arr { shape, data } => (shape, data),
                            SVal::Cell(i) => match self.cells.get(i).cloned() {
                                Some(SVal::Arr { shape, data }) => (shape, data),
                                _ => return Err(SsaError::Type("index on non-array".into())),
                            },
                            _ => return Err(SsaError::Type("index on non-array".into())),
                        };
                        let mut idxs = Vec::new();
                        for a in &args[1..] { idxs.push(self.get(regs, *a)?.as_int()? as usize); }
                        if idxs.len() != shape.len() { return Err(SsaError::Msg("index rank mismatch".into())); }
                        let mut flat = 0usize;
                        for (d, &k) in idxs.iter().enumerate() {
                            if k < 1 || k > shape[d] { return Err(SsaError::Msg("index out of bounds".into())); }
                            flat = flat * shape[d] + (k - 1);
                        }
                        SVal::Int(*data.get(flat).unwrap_or(&0))
                    }
                    Set => {
                        // args[0]=cell(array), args[1..n]=indices, last=value
                        let cellv = self.get(regs, args[0])?.clone();
                        let ci = match cellv { SVal::Cell(i) => i, _ => return Err(SsaError::Type("array store needs a cell".into())) };
                        let value = self.get(regs, *args.last().unwrap())?.as_int()?;
                        let idx_ids = &args[1..args.len() - 1];
                        let (shape,) = match self.cells.get(ci) { Some(SVal::Arr { shape, .. }) => (shape.clone(),), _ => return Err(SsaError::Type("store on non-array".into())) };
                        let mut idxs = Vec::new();
                        for a in idx_ids { idxs.push(self.get(regs, *a)?.as_int()? as usize); }
                        if idxs.len() != shape.len() { return Err(SsaError::Msg("index rank mismatch".into())); }
                        let mut flat = 0usize;
                        for (d, &k) in idxs.iter().enumerate() {
                            if k < 1 || k > shape[d] { return Err(SsaError::Msg("index out of bounds".into())); }
                            flat = flat * shape[d] + (k - 1);
                        }
                        if let Some(SVal::Arr { data, .. }) = self.cells.get_mut(ci) {
                            if let Some(slot) = data.get_mut(flat) { *slot = value; }
                        }
                        return Ok(()); // in-place store: no result register
                    }
                    Sum => {
                        let arr = self.get(regs, args[0])?.clone();
                        match arr {
                            SVal::Arr { data, .. } => SVal::Int(data.iter().sum()),
                            SVal::Cell(i) => match self.cells.get(i).cloned() {
                                Some(SVal::Arr { data, .. }) => SVal::Int(data.iter().sum()),
                                _ => return Err(SsaError::Type("sum on non-array".into())),
                            },
                            SVal::Int(iv) => SVal::Int(iv),
                            _ => return Err(SsaError::Type("sum on non-array".into())),
                        }
                    }
                    Bcast(bop) => {
                        let deref = |v: SVal, cells: &Vec<SVal>| -> SVal {
                            match v { SVal::Cell(i) => cells.get(i).cloned().unwrap_or(SVal::Unit), other => other }
                        };
                        let a0 = deref(self.get(regs, args[0])?.clone(), &self.cells);
                        let b0 = deref(self.get(regs, args[1])?.clone(), &self.cells);
                        bcast_values(*bop, a0, b0)?
                    }
                };
                self.set(regs, *r, out)
            }
            Inst::NewObj(r, fields) => {
                let init: alloc::vec::Vec<(String, SVal)> = fields.iter().map(|f| (f.clone(), SVal::Int(0))).collect();
                self.objs.push(init);
                self.obj_live.push(true);
                self.obj_old.push(false);
                self.obj_roots.push(true); // allocated objects are live roots by default
                self.set(regs, *r, SVal::Obj(self.objs.len() - 1))
            }
            Inst::ObjRoot(obj) => {
                let ov = self.get(regs, *obj)?.clone();
                if let SVal::Obj(i) = ov {
                    if i < self.obj_roots.len() { self.obj_roots[i] = true; }
                }
                Ok(())
            }
            Inst::Schedule(clo) => {
                let cv = self.get(regs, *clo)?.clone();
                self.microtasks.push(cv);
                Ok(())
            }
            Inst::SendMsg(tag, val) => {
                let t = self.get(regs, *tag)?.clone();
                let v = self.get(regs, *val)?.as_int()?;
                let tag_s = match t { SVal::Str(s) => s, _ => String::from("msg") };
                self.mailbox.push((tag_s, v));
                Ok(())
            }
            Inst::RecvTag(r, tag) => {
                let t = self.get(regs, *tag)?.clone();
                let tag_s = match t { SVal::Str(s) => s, _ => String::new() };
                let out = if let Some(pos) = self.mailbox.iter().position(|(k, _)| *k == tag_s) {
                    let (k, v) = self.mailbox.remove(pos);
                    SVal::Msg(Some((k, v)))
                } else {
                    SVal::Msg(None)
                };
                self.set(regs, *r, out)
            }
            Inst::RecvAny(r) => {
                let out = match self.mailbox.pop() {
                    Some((k, v)) => SVal::Msg(Some((k, v))),
                    None => SVal::Msg(None),
                };
                self.set(regs, *r, out)
            }
            Inst::MapOp(r, op, args) => {
                use crate::ssa::MapKind::*;
                let out = match op {
                    New => {
                        let mut m: alloc::vec::Vec<(i64, i64)> = alloc::vec::Vec::new();
                        let mut i = 0;
                        while i + 1 < args.len() {
                            let k = self.get(regs, args[i])?.as_int()?;
                            let v = self.get(regs, args[i + 1])?.as_int()?;
                            if let Some(slot) = m.iter_mut().find(|(kk, _)| *kk == k) { slot.1 = v; } else { m.push((k, v)); }
                            i += 2;
                        }
                        SVal::Map(m)
                    }
                    Assoc => {
                        let mv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.as_int()?;
                        let v = self.get(regs, args[2])?.as_int()?;
                        let mut m = match mv { SVal::Map(m) => m, _ => return Err(SsaError::Type("assoc on non-map".into())) };
                        if let Some(slot) = m.iter_mut().find(|(kk, _)| *kk == k) { slot.1 = v; } else { m.push((k, v)); }
                        SVal::Map(m)
                    }
                    Get => {
                        let mv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.as_int()?;
                        let val = match mv {
                            SVal::Map(m) => m.iter().find(|(kk, _)| *kk == k).map(|(_, v)| *v).unwrap_or(0),
                            SVal::Vec(vs) => vs.get(k as usize).copied().unwrap_or(0),
                            _ => 0,
                        };
                        SVal::Int(val)
                    }
                    Count => {
                        let mv = self.get(regs, args[0])?.clone();
                        let n = match mv { SVal::Map(m) => m.len(), SVal::Vec(v) => v.len(), _ => 0 };
                        SVal::Int(n as i64)
                    }
                };
                self.set(regs, *r, out)
            }
            Inst::CollOp(r, op, args) => {
                use crate::ssa::CollOp::*;
                // Lists/dicts are cell-backed (identity) so in-place set is observable.
                let out = match op {
                    NewList => {
                        let mut v = alloc::vec::Vec::with_capacity(args.len());
                        for a in args { v.push(self.get(regs, *a)?.clone()); }
                        self.cells.push(SVal::List(v));
                        SVal::Cell(self.cells.len() - 1)
                    }
                    Concat => {
                        let resolve = |this: &Self, v: &SVal| -> SVal { match v { SVal::Cell(i) => this.cells.get(*i).cloned().unwrap_or(SVal::Unit), o => o.clone() } };
                        let av = self.get(regs, args[0])?.clone();
                        let bv = self.get(regs, args[1])?.clone();
                        let a = resolve(self, &av); let b = resolve(self, &bv);
                        let mut v: alloc::vec::Vec<SVal> = match a { SVal::List(l) | SVal::Tuple(l) => l, _ => alloc::vec::Vec::new() };
                        match b { SVal::List(l) | SVal::Tuple(l) => v.extend(l), SVal::Unit => {}, other => v.push(other) }
                        self.cells.push(SVal::List(v));
                        SVal::Cell(self.cells.len() - 1)
                    }
                    NewDict => {
                        let mut d: alloc::vec::Vec<(SVal, SVal)> = alloc::vec::Vec::new();
                        let mut i = 0;
                        while i + 1 < args.len() {
                            let k = self.get(regs, args[i])?.clone();
                            let v = self.get(regs, args[i + 1])?.clone();
                            match d.iter_mut().find(|(kk, _)| *kk == k) { Some(slot) => slot.1 = v, None => d.push((k, v)) }
                            i += 2;
                        }
                        self.cells.push(SVal::Dict(d));
                        SVal::Cell(self.cells.len() - 1)
                    }
                    ListGet => {
                        let cv = self.get(regs, args[0])?.clone();
                        let kv = self.get(regs, args[1])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::List(v) | SVal::Tuple(v) => {
                                let idx = match kv { SVal::Int(i) => i, _ => -1 };
                                if idx >= 0 { v.get(idx as usize).cloned().unwrap_or(SVal::Unit) } else { SVal::Unit }
                            }
                            SVal::Dict(d) => d.iter().find(|(kk, _)| *kk == kv).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit),
                            _ => SVal::Unit,
                        }
                    }
                    DictGet => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::Dict(d) => d.iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit),
                            SVal::List(l) => match k { SVal::Int(i) => { let i = i as usize; l.get(i).cloned().unwrap_or(SVal::Unit) } _ => SVal::Unit },
                            SVal::Str(s) => match k { SVal::Int(i) => { let i = i as usize; s.chars().nth(i).map(|c| SVal::Str(c.to_string())).unwrap_or(SVal::Unit) } _ => SVal::Unit },
                            _ => SVal::Unit,
                        }
                    }
                    DictSet => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        let v = self.get(regs, args[2])?.clone();
                        if let SVal::Cell(i) = cv {
                            if let Some(slot) = self.cells.get_mut(i) {
                                match slot {
                                    SVal::Dict(d) => match d.iter_mut().find(|(kk, _)| *kk == k) { Some(s) => s.1 = v, None => d.push((k, v)) },
                                    SVal::List(l) => { if let SVal::Int(idx) = k { let idx = idx as usize; if idx < l.len() { l[idx] = v; } else { l.push(v); } } }
                                    _ => {}
                                }
                            }
                        }
                        cv
                    }
                    Len => {
                        let cv = self.get(regs, args[0])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit), o => o };
                        let n = match coll { SVal::List(v) | SVal::Tuple(v) => v.len(), SVal::Dict(d) => d.len(), SVal::Str(s) => s.chars().count(), SVal::Vec(v) => v.len(), _ => 0 };
                        SVal::Int(n as i64)
                    }
                    Slice => {
                        let cv = self.get(regs, args[0])?.clone();
                        let start = self.get(regs, args[1])?.as_int()?;
                        let end = self.get(regs, args[2])?.as_int()?;
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::List(v) => {
                                let n = v.len() as i64;
                                let (mut s0, mut e0) = (start, end);
                                if s0 < 0 { s0 += n; } if e0 < 0 { e0 += n; }
                                let s0 = s0.max(0) as usize;
                                let e0 = e0.clamp(0, n) as usize;
                                let sub = if s0 <= e0 { v[s0.min(v.len())..e0.min(v.len())].to_vec() } else { alloc::vec::Vec::new() };
                                self.cells.push(SVal::List(sub));
                                SVal::Cell(self.cells.len() - 1)
                            }
                            SVal::Str(st) => {
                                let chars: alloc::vec::Vec<char> = st.chars().collect();
                                let n = chars.len() as i64;
                                let (mut s0, mut e0) = (start, end);
                                if s0 < 0 { s0 += n; } if e0 < 0 { e0 += n; }
                                let s0 = s0.max(0) as usize;
                                let e0 = e0.clamp(0, n) as usize;
                                let sub: String = if s0 <= e0 { chars[s0.min(chars.len())..e0.min(chars.len())].iter().collect() } else { String::new() };
                                SVal::Str(sub)
                            }
                            _ => SVal::Unit,
                        }
                    }
                    DictGetOr => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        let dflt = self.get(regs, args[2])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::Dict(d) => d.iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.clone()).unwrap_or(dflt),
                            SVal::List(v) => match k { SVal::Int(i) if i >= 0 => v.get(i as usize).cloned().unwrap_or(dflt), _ => dflt },
                            _ => dflt,
                        }
                    }
                };
                self.set(regs, *r, out)
            }
            Inst::GenNew(r, fidx, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let tid = self.start_task(prog, *fidx, &vals)?;
                self.set(regs, *r, SVal::Int(tid as i64))
            }
            Inst::GenStep(vr, found, gen) => {
                let tid = self.get(regs, *gen)?.as_int()? as usize;
                let (val, has) = if tid >= self.tasks.len() || self.tasks[tid].done { (SVal::Int(0), false) }
                    else { match self.resume_task(prog, tid)? { true => (self.tasks[tid].yielded.take().unwrap_or(SVal::Int(0)), true), false => (SVal::Int(0), false) } };
                self.set(regs, *vr, val)?;
                self.set(regs, *found, SVal::Int(if has { 1 } else { 0 }))
            }
            Inst::SpawnDyn(r, fidx, args) => {
                // The runtime value is the Opal proto index; SSA function = proto + 1.
                let fi = self.get(regs, *fidx)?.as_int()? as u16 + 1;
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let tid = self.start_task(prog, fi, &vals)?;
                self.set(regs, *r, SVal::Int(tid as i64))
            }
            Inst::Yield(_) => { Ok(()) }
            Inst::SpawnTask(r, fidx, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let tid = self.start_task(prog, *fidx, &vals)?;
                self.set(regs, *r, SVal::Int(tid as i64))
            }
            Inst::Await(r, h) => {
                let tid = self.get(regs, *h)?.as_int()? as usize;
                let out = if tid >= self.tasks.len() { SVal::Unit }
                    else { while !self.tasks[tid].done { if !self.resume_task(prog, tid)? { break; } } self.tasks[tid].result.clone() };
                self.set(regs, *r, out)
            }
            Inst::ObjGet(r, obj, name) => {
                let ov = self.get(regs, *obj)?.clone();
                let out = match ov {
                    SVal::Obj(i) => self.objs.get(i).and_then(|m| m.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())).unwrap_or(SVal::Int(0)),
                    _ => SVal::Int(0),
                };
                self.set(regs, *r, out)
            }
            Inst::ObjSet(obj, name, val) => {
                let ov = self.get(regs, *obj)?.clone();
                let v = self.get(regs, *val)?.clone();
                if let SVal::Obj(i) = ov {
                    if let Some(m) = self.objs.get_mut(i) {
                        match m.iter_mut().find(|(k, _)| k == name) { Some(slot) => slot.1 = v, None => m.push((name.clone(), v)) }
                    }
                }
                Ok(())
            }
            Inst::ObjRelease(obj) => {
                let ov = self.get(regs, *obj)?.clone();
                if let SVal::Obj(i) = ov {
                    if let Some(slot) = self.obj_live.get_mut(i) { *slot = false; }
                }
                Ok(())
            }
            Inst::Syscall(r, args) => {
                // Host syscall stub for the interpreter. mmap(nr=9) allocates a region in
                // `mem` and returns its base address; munmap(nr=11) succeeds; everything else
                // is a benign no-op returning 0 (the native backend performs real syscalls).
                let mut a = [0i64; 7];
                for (i, ar) in args.iter().enumerate().take(7) { a[i] = self.get(regs, *ar)?.as_int()?; }
                let nr = a[0];
                let out = if nr == 9 {
                    // mmap(addr, len, prot, flags, fd, off): len = a[2]
                    let len = a[2].max(1) as usize;
                    let base = (self.mem.len() + 4095) & !4095;
                    self.mem.resize(base + len + 4096, 0);
                    base as i64
                } else {
                    0
                };
                self.set(regs, *r, SVal::Int(out))
            }
            Inst::MemLoad(r, addr) => {
                let a = self.get(regs, *addr)?.as_int()? as usize;
                let mut bytes = [0u8; 8];
                for k in 0..8 { bytes[k] = self.mem.get(a + k).copied().unwrap_or(0); }
                self.set(regs, *r, SVal::Int(i64::from_le_bytes(bytes)))
            }
            Inst::MemStore(addr, val) => {
                let a = self.get(regs, *addr)?.as_int()? as usize;
                let v = self.get(regs, *val)?.as_int()?;
                let bytes = v.to_le_bytes();
                if a + 8 > self.mem.len() { self.mem.resize(a + 8, 0); }
                for k in 0..8 { self.mem[a + k] = bytes[k]; }
                Ok(())
            }
            Inst::MemAlloc(r, n) => {
                let base = (self.mem.len() + 7) & !7;
                self.mem.resize(base + (*n as usize) * 8 + 8, 0);
                self.set(regs, *r, SVal::Int(base as i64))
            }
            Inst::AtomicOp(r, op, args) => {
                let addr = self.get(regs, args[0])?.as_int()? as usize;
                let get = |m: &alloc::vec::Vec<u8>, a: usize| -> i64 {
                    let mut b = [0u8; 8];
                    for k in 0..8 { b[k] = m.get(a + k).copied().unwrap_or(0); }
                    i64::from_le_bytes(b)
                };
                let put = |m: &mut alloc::vec::Vec<u8>, a: usize, v: i64| {
                    if a + 8 > m.len() { m.resize(a + 8, 0); }
                    let b = v.to_le_bytes();
                    for k in 0..8 { m[a + k] = b[k]; }
                };
                let out = match op {
                    AtomicOp::Load => get(&self.mem, addr),
                    AtomicOp::Store => { let v = self.get(regs, args[1])?.as_int()?; put(&mut self.mem, addr, v); v }
                    AtomicOp::Add => { let v = self.get(regs, args[1])?.as_int()?; let old = get(&self.mem, addr); put(&mut self.mem, addr, old.wrapping_add(v)); old }
                    AtomicOp::Sub => { let v = self.get(regs, args[1])?.as_int()?; let old = get(&self.mem, addr); put(&mut self.mem, addr, old.wrapping_sub(v)); old }
                    AtomicOp::Xchg => { let v = self.get(regs, args[1])?.as_int()?; let old = get(&self.mem, addr); put(&mut self.mem, addr, v); old }
                    AtomicOp::Cas => { let expect = self.get(regs, args[1])?.as_int()?; let new = self.get(regs, args[2])?.as_int()?; let old = get(&self.mem, addr); if old == expect { put(&mut self.mem, addr, new); } old }
                };
                self.set(regs, *r, SVal::Int(out))
            }
            Inst::FnAddr(r, _) => { self.set(regs, *r, SVal::Int(0)) }
            Inst::CtxSwitch(_, _) => { /* fibers are native-only; interpreter no-ops */ Ok(()) }
            Inst::LocalAlloc(r, n) => {
                let base = self.cells.len();
                for _ in 0..*n { self.cells.push(SVal::Unit); }
                self.set(regs, *r, SVal::Int(base as i64))
            }
            Inst::LocalGet(r, base, idx) => {
                let b = self.get(regs, *base)?.as_int()? as usize;
                let i = self.get(regs, *idx)?.as_int()? as usize;
                let v = self.cells.get(b + i).cloned().unwrap_or(SVal::Unit);
                self.set(regs, *r, v)
            }
            Inst::LocalSet(base, idx, val) => {
                let b = self.get(regs, *base)?.as_int()? as usize;
                let i = self.get(regs, *idx)?.as_int()? as usize;
                let v = self.get(regs, *val)?.clone();
                if b + i < self.cells.len() { self.cells[b + i] = v; }
                Ok(())
            }
            Inst::StrLenBytes(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let n = match v { SVal::Str(s) => s.len() as i64, _ => 0 };
                self.set(regs, *r, SVal::Int(n))
            }
            Inst::TyOf(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let v = match v { SVal::Cell(i) => self.cells.get(i).cloned().unwrap_or(SVal::Unit), o => o };
                let tag = match v { SVal::Int(_) => 0, SVal::Bool(_) => 1, SVal::Arr { .. } | SVal::List(_) | SVal::Tuple(_) | SVal::Vec(_) => 2, _ => 3 };
                self.set(regs, *r, SVal::Int(tag))
            }
            Inst::StrCharCount(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let n = match v { SVal::Str(s) => s.chars().count() as i64, _ => 0 };
                self.set(regs, *r, SVal::Int(n))
            }
            Inst::VecOp(r, op, args) => {
                use crate::ssa::VecOp::*;
                // vectors live in the cell arena as SVal::Vec (mutable, by identity)
                let out = match op {
                    New => { self.cells.push(SVal::Vec(alloc::vec::Vec::new())); SVal::Cell(self.cells.len() - 1) }
                    Push => {
                        let h = self.get(regs, args[0])?.clone();
                        let v = self.get(regs, args[1])?.as_int()?;
                        if let SVal::Cell(i) = h {
                            if let Some(SVal::Vec(vs)) = self.cells.get_mut(i) { vs.push(v); }
                        }
                        h
                    }
                    Len => {
                        let h = self.get(regs, args[0])?.clone();
                        let n = match &h {
                            SVal::Str(s) => s.chars().count() as i64,
                            SVal::List(v) => v.len() as i64,
                            SVal::Dict(d) => d.len() as i64,
                            SVal::Cell(i) => match self.cells.get(*i) {
                                Some(SVal::Vec(vs)) => vs.len() as i64,
                                Some(SVal::List(vs)) => vs.len() as i64,
                                Some(SVal::Dict(d)) => d.len() as i64,
                                Some(SVal::Str(s)) => s.chars().count() as i64,
                                _ => 0,
                            },
                            _ => 0,
                        };
                        SVal::Int(n)
                    }
                    Get => {
                        let h = self.get(regs, args[0])?.clone();
                        let i = self.get(regs, args[1])?.as_int()?;
                        let v = if let SVal::Cell(c) = h { match self.cells.get(c) { Some(SVal::Vec(vs)) => vs.get(i as usize).copied().unwrap_or(0), _ => 0 } } else { 0 };
                        SVal::Int(v)
                    }
                    Set => {
                        let h = self.get(regs, args[0])?.clone();
                        let i = self.get(regs, args[1])?.as_int()?;
                        let v = self.get(regs, args[2])?.as_int()?;
                        if let SVal::Cell(c) = h {
                            if let Some(SVal::Vec(vs)) = self.cells.get_mut(c) { if (i as usize) < vs.len() { vs[i as usize] = v; } }
                        }
                        SVal::Unit
                    }
                };
                self.set(regs, *r, out)
            }
            Inst::Force(r, t) => {
                let tv = self.get(regs, *t)?.clone();
                match tv {
                    SVal::Thunk(fi, caps) => {
                        let out = self.call(prog, fi, &caps)?;
                        self.set(regs, *r, out)
                    }
                    other => self.set(regs, *r, other),
                }
            }
            Inst::AggSet(r, agg, idx, val) => {
                let a = self.get(regs, *agg)?.clone();
                let i = self.get(regs, *idx)?.as_int()?;
                let v = self.get(regs, *val)?.clone();
                let out = match a {
                    SVal::Agg(mut items) => {
                        if i >= 0 && (i as usize) < items.len() { items[i as usize] = v; }
                        SVal::Agg(items)
                    }
                    _ => return Err(SsaError::Type("index-store into non-aggregate".into())),
                };
                self.set(regs, *r, out)
            }
        }
    }
}

fn eval_builtin(b: crate::ir::B, args: &[SVal]) -> Result<SVal, SsaError> {
    use crate::ir::B::*;
    let arg = |i: usize| -> &SVal { args.get(i).unwrap_or(&SVal::Int(0)) };
    let s = |v: &SVal| -> String { v.show() };
    Ok(match b {
        Upper => SVal::Str(s(arg(0)).to_uppercase()),
        Lower => SVal::Str(s(arg(0)).to_lowercase()),
        Strip => SVal::Str(s(arg(0)).trim().into()),
        Str => SVal::Str(s(arg(0))),
        StrToInt => { let text = s(arg(0)); SVal::Int(text.trim().parse::<i64>().unwrap_or(0)) }
        Abs => SVal::Int(arg(0).as_int()?.abs()),
        OkNew => SVal::Res { ok: true, payload: alloc::boxed::Box::new(arg(0).clone()) },
        ErrNew => SVal::Res { ok: false, payload: alloc::boxed::Box::new(arg(0).clone()) },
        IsOk => SVal::Bool(matches!(arg(0), SVal::Res { ok: true, .. })),
        IsErr => SVal::Bool(matches!(arg(0), SVal::Res { ok: false, .. })),
        OkVal | Unwrap => match arg(0) {
            SVal::Res { ok: true, payload } => (**payload).clone(),
            SVal::Res { ok: false, .. } => SVal::Unit,
            other => other.clone(), // Opal: unwrap(non-Result) passes the value through
        },
        ErrVal | UnwrapErr => match arg(0) {
            SVal::Res { ok: false, payload } => (**payload).clone(),
            _ => SVal::Unit,
        },
        UnwrapOr => match arg(0) {
            SVal::Res { ok: true, payload } => (**payload).clone(),
            _ => arg(1).clone(),
        },
        Expect => match arg(0) {
            SVal::Res { ok: true, payload } => (**payload).clone(),
            SVal::Unit => return Err(SsaError::Msg(alloc::format!("expect: {}", arg(1).show()))),
            other => other.clone(),
        },
        Pow => SVal::Int(powi(arg(0).as_int()?, arg(1).as_int()?)),
        FloorDiv => {
            let x = arg(0).as_int()?; let y = arg(1).as_int()?;
            if y == 0 { return Err(SsaError::DivZero); }
            // Python floor division: round toward negative infinity.
            let q = x / y; let r = x % y;
            SVal::Int(if r != 0 && ((r < 0) != (y < 0)) { q - 1 } else { q })
        }
        // ---- collections ----
        Keys => match arg(0) {
            SVal::Dict(d) => SVal::List(d.iter().map(|(k, _)| k.clone()).collect()),
            _ => SVal::List(alloc::vec::Vec::new()),
        },
        Values => match arg(0) {
            SVal::Dict(d) => SVal::List(d.iter().map(|(_, v)| v.clone()).collect()),
            _ => SVal::List(alloc::vec::Vec::new()),
        },
        Items => match arg(0) {
            SVal::Dict(d) => SVal::List(d.iter().map(|(k, v)| SVal::List(alloc::vec![k.clone(), v.clone()])).collect()),
            _ => SVal::List(alloc::vec::Vec::new()),
        },
        Copy => arg(0).clone(),
        TypeOf => SVal::Str(type_name(arg(0))),
        Pop => match arg(0) {
            SVal::List(v) => v.last().cloned().unwrap_or(SVal::Unit),
            _ => SVal::Unit,
        },
        Sum => {
            let items = as_list(arg(0));
            let mut t: i64 = 0; for x in items { t += x.as_int()?; } SVal::Int(t)
        }
        Sorted => {
            let mut items = as_list_owned(arg(0));
            items.sort_by(|a, b| cmp_vals(a, b));
            SVal::List(items)
        }
        Reversed => { let mut items = as_list_owned(arg(0)); items.reverse(); SVal::List(items) }
        Enumerate => {
            let items = as_list_owned(arg(0));
            SVal::List(items.into_iter().enumerate().map(|(i, v)| SVal::List(alloc::vec![SVal::Int(i as i64), v])).collect())
        }
        MinList => { let items = as_list_owned(arg(0)); items.into_iter().reduce(|a, b| if cmp_vals(&a, &b) == core::cmp::Ordering::Greater { b } else { a }).unwrap_or(SVal::Unit) }
        MaxList => { let items = as_list_owned(arg(0)); items.into_iter().reduce(|a, b| if cmp_vals(&a, &b) == core::cmp::Ordering::Less { b } else { a }).unwrap_or(SVal::Unit) }
        Min => { if cmp_vals(arg(0), arg(1)) == core::cmp::Ordering::Less { arg(0).clone() } else { arg(1).clone() } }
        Max => { if cmp_vals(arg(0), arg(1)) == core::cmp::Ordering::Greater { arg(0).clone() } else { arg(1).clone() } }
        Any => SVal::Bool(as_list(arg(0)).iter().any(|v| v.truthy())),
        All => SVal::Bool(as_list(arg(0)).iter().all(|v| v.truthy())),
        ToTuple => match arg(0) {
            SVal::List(v) => SVal::Tuple(v.clone()),
            other => other.clone(),
        },
        Append => match arg(0).clone() {
            SVal::List(mut v) => { v.push(arg(1).clone()); SVal::List(v) }
            _ => SVal::List(alloc::vec![arg(1).clone()]),
        },
        Count => { let target = arg(1); let n = as_list(arg(0)).iter().filter(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal).count(); SVal::Int(n as i64) }
        Contains => {
            // strings: substring test; otherwise list membership.
            if let SVal::Str(hay) = arg(0) {
                if let SVal::Str(needle) = arg(1) { SVal::Bool(hay.contains(needle.as_str())) }
                else { SVal::Bool(false) }
            } else {
                let target = arg(1);
                SVal::Bool(as_list(arg(0)).iter().any(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal))
            }
        }
        IndexOf | ListIndexStrict => {
            let target = arg(1);
            match as_list(arg(0)).iter().position(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal) {
                Some(i) => SVal::Int(i as i64),
                None => if matches!(b, ListIndexStrict) { return Err(SsaError::Msg("index not found".into())) } else { SVal::Int(-1) },
            }
        }
        Range1 => { let n = arg(0).as_int()?; SVal::List((0..n.max(0)).map(SVal::Int).collect()) }
        Range => { let a = arg(0).as_int()?; let z = arg(1).as_int()?; SVal::List((a..z).map(SVal::Int).collect()) }
        Zip => { let a = as_list_owned(arg(0)); let b = as_list_owned(arg(1)); SVal::List(a.into_iter().zip(b).map(|(x, y)| SVal::List(alloc::vec![x, y])).collect()) }
        // ---- strings ----
        Split => {
            let text = s(arg(0)); let sep = s(arg(1));
            let parts: alloc::vec::Vec<SVal> = if sep.is_empty() { text.chars().map(|c| SVal::Str(c.to_string())).collect() }
                else { text.split(sep.as_str()).map(|p| SVal::Str(String::from(p))).collect() };
            SVal::List(parts)
        }
        Join => {
            let items = as_list(arg(1));
            let sep = s(arg(0));
            let strs: alloc::vec::Vec<String> = items.iter().map(|v| v.show()).collect();
            SVal::Str(strs.join(&sep))
        }
        Find => SVal::Int(s(arg(0)).find(s(arg(1)).as_str()).map(|i| i as i64).unwrap_or(-1)),
        StartsWith => SVal::Bool(s(arg(0)).starts_with(s(arg(1)).as_str())),
        EndsWith => SVal::Bool(s(arg(0)).ends_with(s(arg(1)).as_str())),
        Replace => SVal::Str(s(arg(0)).replace(s(arg(1)).as_str(), s(arg(2)).as_str())),
        Replace3 => SVal::Str(s(arg(0)).replace(s(arg(1)).as_str(), s(arg(2)).as_str())),
        Format => { let fmt = s(arg(0)); SVal::Str(crate::ssa::format_template(&fmt, arg(1))) }
        // ---- sets (list-backed: dedup by value equality) ----
        SetNew => { let items = as_list_owned(arg(0)); SVal::List(dedup(items)) }
        SetAdd => { let mut items = as_list_owned(arg(0)); if !items.iter().any(|x| cmp_vals(x, arg(1)) == core::cmp::Ordering::Equal) { items.push(arg(1).clone()); } SVal::List(items) }
        SetUnion => { let mut items = as_list_owned(arg(0)); for x in as_list_owned(arg(1)) { if !items.iter().any(|y| cmp_vals(y, &x) == core::cmp::Ordering::Equal) { items.push(x); } } SVal::List(items) }
        SetIntersection => { let rhs = as_list_owned(arg(1)); let out = as_list_owned(arg(0)).into_iter().filter(|x| rhs.iter().any(|y| cmp_vals(y, x) == core::cmp::Ordering::Equal)).collect(); SVal::List(dedup(out)) }
        SetDifference => { let rhs = as_list_owned(arg(1)); let out = as_list_owned(arg(0)).into_iter().filter(|x| !rhs.iter().any(|y| cmp_vals(y, x) == core::cmp::Ordering::Equal)).collect(); SVal::List(dedup(out)) }
        // ---- dict mutation / Result combinators ----
        DictPop => {
            let key = arg(1).clone();
            let dflt = if args.len() > 2 { arg(2).clone() } else { SVal::Unit };
            match arg(0) {
                SVal::Dict(d) => d.iter().find(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal).map(|(_, v)| v.clone()).unwrap_or(dflt),
                _ => dflt,
            }
        }
        DictUpdate => {
            let mut base = match arg(0) { SVal::Dict(d) => d.clone(), _ => alloc::vec::Vec::new() };
            if let SVal::Dict(other) = arg(1) {
                for (k, v) in other { if let Some(slot) = base.iter_mut().find(|(kk, _)| cmp_vals(kk, k) == core::cmp::Ordering::Equal) { slot.1 = v.clone(); } else { base.push((k.clone(), v.clone())); } }
            }
            SVal::Dict(base)
        }
        SetDefault => {
            let key = arg(1).clone();
            let dflt = arg(2).clone();
            match arg(0) {
                SVal::Dict(d) => d.iter().find(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal).map(|(_, v)| v.clone()).unwrap_or(dflt),
                _ => dflt,
            }
        }
        MapOk => match arg(0) {
            SVal::Res { ok: true, payload } => SVal::Res { ok: true, payload: alloc::boxed::Box::new(SVal::Int(payload.as_int().unwrap_or(0).wrapping_add(arg(1).as_int().unwrap_or(0)))) },
            other => other.clone(),
        },
        MapErr => match arg(0) {
            SVal::Res { ok: false, payload } => SVal::Res { ok: false, payload: alloc::boxed::Box::new(SVal::Int(payload.as_int().unwrap_or(0).wrapping_add(arg(1).as_int().unwrap_or(0)))) },
            other => other.clone(),
        },
        AndThen => match arg(0) {
            SVal::Res { ok: true, .. } => SVal::Res { ok: true, payload: alloc::boxed::Box::new(arg(1).clone()) },
            other => other.clone(),
        },
        _ => return Err(SsaError::Msg(alloc::format!("builtin {:?} not in SSA eval subset", b))),
    })
}

/// Render a Python/Opal-style format template `"{:>5}".format(args)` where `args` is a list.
/// Supports `{}`, `{n}`, and a simple `{:>N}`, `{:<N}`, `{:^N}`, `{:0N}`, `{:N}` alignment spec.
pub(crate) fn format_template(fmt: &str, args: &SVal) -> String {
    let items: alloc::vec::Vec<SVal> = match args { SVal::List(v) => v.clone(), other => alloc::vec![other.clone()] };
    let mut out = String::new();
    let chars: alloc::vec::Vec<char> = fmt.chars().collect();
    let mut i = 0;
    let mut auto = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            if i + 1 < chars.len() && chars[i + 1] == '{' { out.push('{'); i += 2; continue; }
            // find closing }
            let mut j = i + 1;
            let mut spec = String::new();
            while j < chars.len() && chars[j] != '}' { spec.push(chars[j]); j += 1; }
            if j >= chars.len() { out.push('{'); i += 1; continue; }
            // spec: "idx" or "idx:fmtspec" or ":fmtspec"
            let (idx_part, fmt_spec) = match spec.split_once(':') {
                Some((a, b)) => (a.to_string(), Some(b.to_string())),
                None => (spec.clone(), None),
            };
            let idx = if idx_part.is_empty() { let k = auto; auto += 1; k }
                else { idx_part.parse::<usize>().unwrap_or(0) };
            let val = items.get(idx).cloned().unwrap_or(SVal::Unit);
            let text = val.show();
            let rendered = match fmt_spec {
                Some(fs) => apply_fmt_spec(&text, &fs),
                None => text,
            };
            out.push_str(&rendered);
            i = j + 1;
        } else if c == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
            out.push('}'); i += 2;
        } else { out.push(c); i += 1; }
    }
    out
}

/// Python `%`-style formatting: `%s` (str), `%d` (int), `%%` (literal %).
fn percent_format(fmt: &str, args: &[SVal]) -> String {
    let mut out = String::new();
    let chars: alloc::vec::Vec<char> = fmt.chars().collect();
    let mut i = 0; let mut ai = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            match chars[i + 1] {
                's' => { out.push_str(&args.get(ai).map(|v| v.show()).unwrap_or_default()); ai += 1; i += 2; }
                'd' => { out.push_str(&args.get(ai).map(|v| v.as_int().unwrap_or(0).to_string()).unwrap_or_default()); ai += 1; i += 2; }
                '%' => { out.push('%'); i += 2; }
                _ => { out.push('%'); i += 1; }
            }
        } else { out.push(chars[i]); i += 1; }
    }
    out
}

/// Apply a `{:>5}` / `{:<5}` / `{:^5}` / `{:05}` width spec to `text`.
fn apply_fmt_spec(text: &str, spec: &str) -> String {
    let chars: alloc::vec::Vec<char> = spec.chars().collect();
    let mut i = 0;
    let mut fill = ' ';
    let mut align = '>';
    if i < chars.len() && (chars[i] == '<' || chars[i] == '>' || chars[i] == '^') { align = chars[i]; i += 1; }
    let mut zero = false;
    if i < chars.len() && chars[i] == '0' { zero = true; i += 1; }
    let width: usize = chars[i..].iter().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
    if zero { fill = '0'; if align == '>' { align = '>'; } }
    let n = text.chars().count();
    if width <= n { return String::from(text); }
    let pad = width - n;
    match align {
        '<' => { let mut s = String::from(text); s.extend(core::iter::repeat(fill).take(pad)); s }
        '^' => { let l = pad / 2; let r = pad - l; let mut s = String::new(); s.extend(core::iter::repeat(fill).take(l)); s.push_str(text); s.extend(core::iter::repeat(fill).take(r)); s }
        _ => { let mut s = String::new(); s.extend(core::iter::repeat(fill).take(pad)); s.push_str(text); s }
    }
}

/// `base ** exp` (i64, saturating via wrapping on overflow like the runtime).
fn powi(base: i64, exp: i64) -> i64 {
    if exp < 0 { return 0; }
    let mut r: i64 = 1;
    let mut e = exp;
    let mut b = base;
    while e > 0 {
        if e & 1 == 1 { r = r.wrapping_mul(b); }
        e >>= 1;
        if e > 0 { b = b.wrapping_mul(b); }
    }
    r
}

fn dedup(items: alloc::vec::Vec<SVal>) -> alloc::vec::Vec<SVal> {
    let mut out: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
    for x in items { if !out.iter().any(|y| cmp_vals(y, &x) == core::cmp::Ordering::Equal) { out.push(x); } }
    out
}
/// Best-effort application of a value to a closure (the SSA builtin path has no interpreter
/// context to call a `Clo`; map combinators that receive a closure fall back to identity).
fn call_closure(_f: &SVal, v: SVal) -> SVal { v }

fn type_name(v: &SVal) -> String {
    match v {
        SVal::Int(_) => "int", SVal::Bool(_) => "bool", SVal::Str(_) => "str",
        SVal::List(_) => "list", SVal::Tuple(_) => "tuple", SVal::Dict(_) => "dict", SVal::Unit => "none",
        SVal::Res { .. } => "result", SVal::Agg(_) => "tuple", _ => "object",
    }.into()
}

fn as_list<'a>(v: &'a SVal) -> &'a [SVal] {
    match v {
        SVal::List(items) | SVal::Tuple(items) => items.as_slice(),
        SVal::Cell(_) => &[],
        _ => core::slice::from_ref(v),
    }
}
fn as_list_owned(v: &SVal) -> alloc::vec::Vec<SVal> {
    match v {
        SVal::List(items) | SVal::Tuple(items) => items.clone(),
        SVal::Dict(d) => d.iter().map(|(k, _)| k.clone()).collect(),
        _ => alloc::vec![v.clone()],
    }
}
fn cmp_vals(a: &SVal, b: &SVal) -> core::cmp::Ordering {
    match (a, b) {
        (SVal::Str(x), SVal::Str(y)) => x.cmp(y),
        (SVal::Bool(x), SVal::Bool(y)) => x.cmp(y),
        _ => a.as_int().unwrap_or(0).cmp(&b.as_int().unwrap_or(0)),
    }
}

fn bcast_values(op: BinOp, a: SVal, b: SVal) -> Result<SVal, SsaError> {
    match (&a, &b) {
        (SVal::Int(_), SVal::Int(_)) => eval_bin(op, a, b),
        _ => {
            let (shape_a, da) = match &a { SVal::Arr { shape, data } => (shape.clone(), data.clone()), SVal::Int(i) => (alloc::vec::Vec::new(), alloc::vec![*i]), _ => return Err(SsaError::Type("bcast operand".into())) };
            let (shape_b, db) = match &b { SVal::Arr { shape, data } => (shape.clone(), data.clone()), SVal::Int(i) => (alloc::vec::Vec::new(), alloc::vec![*i]), _ => return Err(SsaError::Type("bcast operand".into())) };
            let out_shape = if !shape_a.is_empty() { shape_a } else { shape_b };
            let n = out_shape.iter().product::<usize>().max(1);
            let av = if da.len() == 1 && n > 1 { alloc::vec![da[0]; n] } else { da };
            let bv = if db.len() == 1 && n > 1 { alloc::vec![db[0]; n] } else { db };
            if av.len() != bv.len() { return Err(SsaError::Msg("broadcast shape mismatch".into())); }
            let mut out = alloc::vec::Vec::with_capacity(n);
            for i in 0..n {
                let r = eval_bin(op, SVal::Int(av[i]), SVal::Int(bv[i]))?;
                out.push(match r { SVal::Int(x) => x, SVal::Bool(bb) => if bb { 1 } else { 0 }, _ => 0 });
            }
            Ok(SVal::Arr { shape: out_shape, data: out })
        }
    }
}

fn eval_bin(op: BinOp, a: SVal, b: SVal) -> Result<SVal, SsaError> {
    use BinOp::*;
    // Python/Opal %-style string formatting: `fmt % args` (args scalar or list).
    if op == Mod {
        if let SVal::Str(fmt) = &a {
            let items: alloc::vec::Vec<SVal> = match &b {
                SVal::List(v) => v.clone(),
                other => alloc::vec![other.clone()],
            };
            return Ok(SVal::Str(percent_format(fmt, &items)));
        }
    }
    // string repetition: "ab" * 3
    if op == Mul {
        if let SVal::Str(x) = &a { if let Ok(n) = b.as_int() { return Ok(SVal::Str(x.repeat(n.max(0) as usize))); } }
        if let SVal::Str(y) = &b { if let Ok(n) = a.as_int() { return Ok(SVal::Str(y.repeat(n.max(0) as usize))); } }
    }
    // string concatenation
    if op == Add {
        if let (SVal::Str(x), SVal::Str(y)) = (&a, &b) {
            let mut s = x.clone();
            s.push_str(y);
            return Ok(SVal::Str(s));
        }
    }
    match op {
        LtU | GtU | LeU | GeU => {
            let x = a.as_int()? as u64; let y = b.as_int()? as u64;
            let r = match op { LtU => x<y, GtU => x>y, LeU => x<=y, _ => x>=y };
            Ok(SVal::Bool(r))
        }
        Eq | Ne | Lt | Gt | Le | Ge => {
            // Structural equality for lists/dicts/aggregates (Opal tuple/list `==`).
            if matches!(op, Eq | Ne) {
                let eq = match (&a, &b) {
                    (SVal::List(x), SVal::List(y)) | (SVal::Tuple(x), SVal::Tuple(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| cmp_vals(p, q) == core::cmp::Ordering::Equal),
                    (SVal::Dict(x), SVal::Dict(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| cmp_vals(k, k2) == core::cmp::Ordering::Equal && cmp_vals(v, v2) == core::cmp::Ordering::Equal)),
                    (SVal::Bool(x), SVal::Bool(y)) => x == y,
                    (SVal::Unit, SVal::Unit) => true,
                    (SVal::Str(x), SVal::Str(y)) => x == y,
                    (SVal::Rec(x), SVal::Rec(y)) => {
                        x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| k == k2 && cmp_vals(v, v2) == core::cmp::Ordering::Equal))
                    }
                    _ => match (a.as_int(), b.as_int()) { (Ok(x), Ok(y)) => x == y, _ => false },
                };
                return Ok(SVal::Bool(if matches!(op, Eq) { eq } else { !eq }));
            }
            let ord = match (&a, &b) {
                (SVal::Str(x), SVal::Str(y)) => x.cmp(y) as i8,
                _ => {
                    let x = a.as_int()?;
                    let y = b.as_int()?;
                    match x.cmp(&y) {
                        core::cmp::Ordering::Less => -1,
                        core::cmp::Ordering::Equal => 0,
                        core::cmp::Ordering::Greater => 1,
                    }
                }
            };
            let r = match op {
                Eq => ord == 0,
                Ne => ord != 0,
                Lt => ord < 0,
                Gt => ord > 0,
                Le => ord <= 0,
                Ge => ord >= 0,
                _ => unreachable!(),
            };
            Ok(SVal::Bool(r))
        }
        And => Ok(SVal::Bool(a.truthy() && b.truthy())),
        Or => Ok(SVal::Bool(a.truthy() || b.truthy())),
        DivU => { let x = a.as_int()? as u64; let y = b.as_int()? as u64; if y==0 { return Ok(SVal::Int(0)); } Ok(SVal::Int((x/y) as i64)) }
        ModU => { let x = a.as_int()? as u64; let y = b.as_int()? as u64; if y==0 { return Ok(SVal::Int(0)); } Ok(SVal::Int((x%y) as i64)) }
        Add | Sub | Mul | Div | Mod => {
            let x = a.as_int()?;
            let y = b.as_int()?;
            let v = match op {
                Add => x.wrapping_add(y),
                Sub => x.wrapping_sub(y),
                Mul => x.wrapping_mul(y),
                Div => { if y == 0 { return Err(SsaError::DivZero); } x.wrapping_div(y) }
                Mod => { if y == 0 { return Err(SsaError::DivZero); } x.wrapping_rem(y) }
                _ => unreachable!(),
            };
            Ok(SVal::Int(v))
        }
    }
}

// =====================================================================================
// Builder — a structured, environment-based SSA constructor
// =====================================================================================
//
// A frontend keeps a variable environment (`name -> current Reg`) and builds straight-line
// code with `const`/`bin`/`load`/`define`/`call`/`print`. Structured `if_else` / `while_`
// create blocks and thread the live variables through **block parameters** (phi), so the
// result is well-formed SSA with no reconstruction guesswork.

pub struct FnBuilder {
    name: String,
    types: Vec<Ty>,
    blocks: Vec<Block>,
    /// Current block being filled.
    cur: BlockId,
    /// Current variable environment: name -> Reg.
    env: BTreeMap<String, Reg>,
    /// Whether the current block already has a terminator.
    terminated: bool,
    /// Loop context stack for break/continue: (loop head id, exit id, param names).
    loops: Vec<(BlockId, BlockId, Vec<(String, Ty)>)>,
    /// Indices of generator functions (callers collect yields into a list).
    pub gens: alloc::collections::BTreeSet<u16>,
}

impl FnBuilder {
    /// Start a function. `params` are the entry block's parameters (the function args).
    pub fn new(name: &str, params: &[(&str, Ty)]) -> Self {
        let mut types = Vec::new();
        let mut pregs = Vec::new();
        let mut env = BTreeMap::new();
        for (pname, ty) in params {
            let r = types.len() as Reg;
            types.push(*ty);
            pregs.push(r);
            env.insert(String::from(*pname), r);
        }
        let blocks = alloc::vec![Block { params: pregs, insts: Vec::new(), term: Term::Halt }];
        FnBuilder { name: String::from(name), types, blocks, cur: 0, env, terminated: false, loops: Vec::new(), gens: alloc::collections::BTreeSet::new() }
    }

    fn fresh(&mut self, ty: Ty) -> Reg {
        let r = self.types.len() as Reg;
        self.types.push(ty);
        r
    }

    fn new_block(&mut self, params: &[(String, Ty)]) -> (BlockId, Vec<Reg>) {
        // allocate param registers first (types), then the block.
        let mut pregs = Vec::with_capacity(params.len());
        for (_, ty) in params {
            pregs.push(self.fresh(*ty));
        }
        let id = self.blocks.len() as BlockId;
        self.blocks.push(Block { params: pregs.clone(), insts: Vec::new(), term: Term::Halt });
        (id, pregs)
    }

    fn snapshot_env(&self) -> Vec<(String, Ty, Reg)> {
        self.env.iter().map(|(k, r)| (k.clone(), self.types[*r as usize], *r)).collect()
    }

    fn set_env_regs(&mut self, names: &[(String, Ty)], regs: &[Reg]) {
        // Each block's environment is EXACTLY its parameters — clear first so variables
        // introduced inside another block (loop body / branch) never leak across the edge.
        self.env.clear();
        for ((n, _), r) in names.iter().zip(regs) {
            self.env.insert(n.clone(), *r);
        }
    }

    // ---- values ----

    pub fn const_i64(&mut self, v: i64) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::I64(r, v));
        r
    }
    pub fn const_bool(&mut self, v: bool) -> Reg {
        let r = self.fresh(Ty::Bool);
        self.push(Inst::Bool(r, v));
        r
    }
    /// `dst = null` (the absent value, distinct from 0).
    pub fn const_null(&mut self) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::Null(r));
        r
    }
    pub fn const_str(&mut self, s: &str) -> Reg {
        let r = self.fresh(Ty::Str);
        self.push(Inst::Str(r, String::from(s)));
        r
    }
    pub fn bin(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        let ty = if op.is_compare() || matches!(op, BinOp::And | BinOp::Or) { Ty::Bool } else { self.types[a as usize] };
        let r = self.fresh(ty);
        self.push(Inst::Bin(r, op, a, b));
        r
    }
    pub fn neg(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Neg(r, a));
        r
    }
    pub fn not(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::Bool);
        self.push(Inst::Not(r, a));
        r
    }
    pub fn builtin(&mut self, b: crate::ir::B, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::Builtin(r, b, args.to_vec()));
        r
    }
    /// Call a function by name (resolved at link time against imported modules).
    pub fn call_extern(&mut self, name: &str, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::CallExtern(r, String::from(name), args.to_vec()));
        r
    }
    pub fn call(&mut self, fidx: u16, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::Call(r, fidx, args.to_vec()));
        r
    }
    pub fn print(&mut self, a: Reg) {
        self.push(Inst::Print(a));
    }
    /// `dst = new aggregate [vals…]`.
    pub fn new_agg(&mut self, vals: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit); // aggregates are dynamically-typed; type tracked loosely
        self.push(Inst::NewAgg(r, vals.to_vec()));
        r
    }
    /// `dst = agg[idx]`.
    pub fn agg_get(&mut self, agg: Reg, idx: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::AggGet(r, agg, idx));
        r
    }
    /// `dst = rec with .name = val` (functional update).
    pub fn agg_set(&mut self, agg: Reg, idx: Reg, val: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::AggSet(r, agg, idx, val));
        r
    }
    /// `dst = new record {name: val, …}`.
    pub fn new_rec(&mut self, fields: &[(&str, Reg)]) -> Reg {
        let r = self.fresh(Ty::Unit);
        let v: Vec<(String, Reg)> = fields.iter().map(|(k, r)| (String::from(*k), *r)).collect();
        self.push(Inst::NewRec(r, v));
        r
    }
    /// `dst = rec.name`.
    pub fn field_get(&mut self, rec: Reg, name: &str) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::FieldGet(r, rec, String::from(name)));
        r
    }
    /// `dst = rec with .name = val` (functional update).
    pub fn field_set(&mut self, rec: Reg, name: &str, val: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::FieldSet(r, rec, String::from(name), val));
        r
    }
    /// `dst = closure(func, captured…)`.
    pub fn make_closure(&mut self, fidx: u16, caps: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::MakeClosure(r, fidx, caps.to_vec()));
        r
    }
    /// `dst = f(arg)` for a closure value.
    pub fn call_ind(&mut self, f: Reg, arg: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::CallInd(r, f, arg));
        r
    }
    pub fn call_ind2(&mut self, f: Reg, a: Reg, b: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::CallInd2(r, f, a, b));
        r
    }
    /// Call a first-class closure value with an arbitrary argument list (caps first).
    pub fn apply(&mut self, f: Reg, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::Apply(r, f, args.to_vec()));
        r
    }
    /// `dst = thunk(func, captured…)`.
    pub fn make_thunk(&mut self, fidx: u16, caps: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::MakeThunk(r, fidx, caps.to_vec()));
        r
    }
    /// `dst = force(thunk)`.
    pub fn force(&mut self, t: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::Force(r, t));
        r
    }
    /// `dst = new ref cell holding val`.
    pub fn ref_new(&mut self, val: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RefNew(r, val));
        r
    }
    /// `dst = *cell`.
    pub fn ref_get(&mut self, cell: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RefGet(r, cell));
        r
    }
    /// `*cell = val`.
    pub fn ref_set(&mut self, cell: Reg, val: Reg) {
        self.push(Inst::RefSet(cell, val));
    }
    /// `dst = zeros(d0, …)`.
    pub fn zeros(&mut self, dims: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ArrOp(r, ArrOp::Zeros, dims.to_vec()));
        r
    }
    /// `dst = a[i, j, …]` (args = array then indices).
    pub fn arr_index(&mut self, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ArrOp(r, ArrOp::Index, args.to_vec()));
        r
    }
    /// `a[i, j, …] = v` (args = array, indices…, value).
    pub fn arr_set(&mut self, args: &[Reg]) {
        self.push(Inst::ArrOp(u32::MAX, ArrOp::Set, args.to_vec()));
    }
    /// `dst = sum(a)`.
    pub fn arr_sum(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ArrOp(r, ArrOp::Sum, alloc::vec![a]));
        r
    }
    /// `dst = a .op b`.
    pub fn arr_bcast(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ArrOp(r, ArrOp::Bcast(op), alloc::vec![a, b]));
        r
    }
    /// `dst = new object {fields}`.
    pub fn new_obj(&mut self, fields: &[&str]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::NewObj(r, fields.iter().map(|s| String::from(*s)).collect()));
        r
    }
    /// `dst = obj.name`.
    pub fn obj_get(&mut self, obj: Reg, name: &str) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ObjGet(r, obj, String::from(name)));
        r
    }
    /// `obj.name = val`.
    pub fn obj_set(&mut self, obj: Reg, name: &str, val: Reg) {
        self.push(Inst::ObjSet(obj, String::from(name), val));
    }
    /// Release one strong ref to an identity object.
    pub fn obj_release(&mut self, obj: Reg) {
        self.push(Inst::ObjRelease(obj));
    }
    /// Mark an object as a GC root.
    pub fn obj_root(&mut self, obj: Reg) {
        self.push(Inst::ObjRoot(obj));
    }
    /// Enqueue a closure as a microtask.
    pub fn schedule(&mut self, clo: Reg) {
        self.push(Inst::Schedule(clo));
    }
    /// Enqueue a tagged message (tag is a str reg, val an int reg).
    /// `send(to_domain, value)` — deliver to another domain's mailbox.
    pub fn send_msg_to(&mut self, to: Reg, val: Reg) {
        self.push(Inst::SendMsgTo(to, val));
    }
    /// `dst = recv()` — take a message from this domain's mailbox (yields if empty).
    pub fn recv_msg(&mut self) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RecvMsg(r));
        r
    }
    /// `dst = gen_new(func, args…)` — a suspended generator over `func`.
    pub fn gen_new(&mut self, fidx: u16, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::GenNew(r, fidx, args.to_vec()));
        r
    }
    /// `(dst, found) = gen_step(gen)` — resume a generator: `dst` is the yielded value,
    /// `found` is 1 if it yielded or 0 when exhausted.
    pub fn gen_step(&mut self, gen: Reg) -> (Reg, Reg) {
        let v = self.fresh(Ty::Unit);
        let f = self.fresh(Ty::I64);
        self.push(Inst::GenStep(v, f, gen));
        (v, f)
    }
    /// Suspend the current generator, yielding `val`.
    pub fn yield_val(&mut self, val: Reg) {
        self.push(Inst::Yield(val));
    }
    /// `dst = spawn(func, args…)` — schedule a task; yields its handle.
    pub fn spawn_task(&mut self, fidx: u16, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::SpawnTask(r, fidx, args.to_vec()));
        r
    }
    /// `dst = await(handle)` — run a task to completion, producing its result.
    pub fn await_task(&mut self, handle: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::Await(r, handle));
        r
    }
    pub fn send_msg(&mut self, tag: Reg, val: Reg) {
        self.push(Inst::SendMsg(tag, val));
    }
    /// `dst = recv {tag}`.
    pub fn recv_tag(&mut self, tag: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RecvTag(r, tag));
        r
    }
    /// `dst = recv` (any).
    pub fn recv_any(&mut self) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RecvAny(r));
        r
    }
    /// dynamic list/dict op (Opal containers).
    pub fn coll_op(&mut self, op: CollOp, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::CollOp(r, op, args.to_vec()));
        r
    }
    /// persistent map/collection op.
    pub fn map_op(&mut self, op: MapKind, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::MapOp(r, op, args.to_vec()));
        r
    }
    /// `dst = syscall(nr, a…)`.
    pub fn syscall(&mut self, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Syscall(r, args.to_vec()));
        r
    }
    /// `dst = load_i64(addr)`.
    pub fn mem_load(&mut self, addr: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::MemLoad(r, addr));
        r
    }
    /// `store_i64(addr, val)`.
    pub fn mem_store(&mut self, addr: Reg, val: Reg) {
        self.push(Inst::MemStore(addr, val));
    }
    /// `dst = alloc(nfields)` — memory-backed object base address.
    pub fn mem_alloc(&mut self, nfields: u32) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::MemAlloc(r, nfields));
        r
    }
    /// `dst = atomic op(args…)`.
    pub fn atomic(&mut self, op: AtomicOp, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::AtomicOp(r, op, args.to_vec()));
        r
    }
    /// `dst = &func`.
    pub fn fn_addr(&mut self, fidx: u16) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::FnAddr(r, fidx));
        r
    }
    /// `ctx_switch(save_slot, next_sp)`.
    pub fn ctx_switch(&mut self, save: Reg, sp: Reg) {
        self.push(Inst::CtxSwitch(save, sp));
    }
    /// growable-vector op.
    pub fn vec_op(&mut self, op: VecOp, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::VecOp(r, op, args.to_vec()));
        r
    }
    /// `dst = byte_len(s)`.
    pub fn str_len_bytes(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::StrLenBytes(r, a));
        r
    }
    /// `dst = char_count(s)`.
    /// `dst = ty_tag(v)` — runtime type tag (0 Int, 1 Bool, 2 Array) for multiple dispatch.
    pub fn ty_tag(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::TyOf(r, a));
        r
    }
    /// Multiple-dispatch call. `tags[i]` is the runtime type tag of `args[i]` (0 Int, 1 Bool,
    /// 2 Array). `cands` is `(param-tag-vec, ssafn)` for the method name, tried in order; the
    /// first whose param tags all match the runtime tags is called. If none match, a runtime
    /// error is raised. Returns the call's result register.
    pub fn dispatch_chain(
        &mut self,
        tags: &[Reg],
        cands: &[(alloc::vec::Vec<u8>, u16)],
        args: &[Reg],
    ) -> Result<Reg, SsaError> {
        let z = self.const_i64(0);
        let out_cell = self.ref_new(z);
        self.dispatch_from(tags, cands, args, out_cell)?;
        Ok(self.ref_get(out_cell))
    }

    fn dispatch_from(
        &mut self,
        tags: &[Reg],
        cands: &[(alloc::vec::Vec<u8>, u16)],
        args: &[Reg],
        out_cell: Reg,
    ) -> Result<(), SsaError> {
        if cands.is_empty() {
            // No method matches: raise a RUNTIME error (division by zero) so the program
            // traps at execution, matching the private interpreter's dispatch error.
            let one = self.const_i64(1);
            let zero = self.const_i64(0);
            let _ = self.bin(BinOp::Div, one, zero);
            return Ok(());
        }
        let (param_tags, fidx) = &cands[0];
        let mut cond = self.const_bool(true);
        for (t, want) in tags.iter().zip(param_tags.iter()) {
            let wantr = self.const_i64(*want as i64);
            let eq = self.bin(BinOp::Eq, *t, wantr);
            cond = self.bin(BinOp::And, cond, eq);
        }
        let rest = cands[1..].to_vec();
        let args2: alloc::vec::Vec<Reg> = args.to_vec();
        let tags2: alloc::vec::Vec<Reg> = tags.to_vec();
        let f = *fidx;
        self.if_else(
            cond,
            |b| { let a: alloc::vec::Vec<Reg> = args2.clone(); let r = b.call(f, &a, Ty::I64); b.ref_set(out_cell, r); Ok(()) },
            |b| b.dispatch_from(&tags2, &rest, &args2, out_cell),
        )
    }

    pub fn str_char_count(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::StrCharCount(r, a));
        r
    }
    /// allocate a locals array of `n` cells; returns base index reg.
    pub fn local_alloc(&mut self, n: u16) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::LocalAlloc(r, n));
        r
    }
    /// `dst = locals[base+idx]`.
    pub fn local_get(&mut self, base: Reg, idx: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::LocalGet(r, base, idx));
        r
    }
    /// `locals[base+idx] = val`.
    pub fn local_set(&mut self, base: Reg, idx: Reg, val: Reg) {
        self.push(Inst::LocalSet(base, idx, val));
    }

    /// Define a named variable as `reg` (straight-line SSA rename).
    pub fn define(&mut self, name: &str, reg: Reg) {
        self.env.insert(String::from(name), reg);
    }
    /// Read a named variable.
    pub fn load(&self, name: &str) -> Result<Reg, SsaError> {
        self.env.get(name).copied().ok_or_else(|| SsaError::Msg(alloc::format!("undefined var `{}`", name)))
    }
    /// Names currently bound in the environment (for closure free-variable capture).
    pub fn env_names(&self) -> alloc::vec::Vec<String> {
        self.env.keys().cloned().collect()
    }
    /// Current block being filled (for capturing joins in lifted closures).
    pub fn cur_block(&self) -> BlockId {
        self.cur
    }
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }
    pub fn ty_of(&self, r: Reg) -> Ty {
        self.types[r as usize]
    }

    fn push(&mut self, i: Inst) {
        self.blocks[self.cur as usize].insts.push(i);
    }

    // ---- control flow ----

    /// `if cond { then } else { else }`. Variables live before the branch are threaded
    /// through block parameters so definitions inside either arm merge at the join.
    pub fn if_else<FT, FE>(&mut self, cond: Reg, then_f: FT, else_f: FE) -> Result<(), SsaError>
    where
        FT: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
        FE: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (then_id, then_params) = self.new_block(&pre_names);
        let (else_id, else_params) = self.new_block(&pre_names);
        let (join_id, join_params) = self.new_block(&pre_names);

        // terminate the current block with a branch
        self.set_term(Term::Br(cond, then_id, pre_regs.clone(), else_id, pre_regs));

        // then arm — jump to join with ONLY the pre-branch variables (the join block's
        // params), so any branch-introduced variables don't corrupt the arity/dominance.
        self.enter_block(then_id, &pre_names, &then_params);
        then_f(self)?;
        if !self.terminated {
            let then_regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Jmp(join_id, then_regs));
        }

        // else arm (reset env to pre-branch state)
        self.enter_block(else_id, &pre_names, &else_params);
        else_f(self)?;
        if !self.terminated {
            let else_regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Jmp(join_id, else_regs));
        }

        // join
        self.enter_block(join_id, &pre_names, &join_params);
        Ok(())
    }

    /// `while cond { body }`.
    pub fn while_loop<FC, FB>(&mut self, mut cond_f: FC, mut body_f: FB) -> Result<(), SsaError>
    where
        FC: FnMut(&mut FnBuilder) -> Result<Reg, SsaError>,
        FB: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (head_id, head_params) = self.new_block(&pre_names);
        let (body_id, body_params) = self.new_block(&pre_names);
        let (exit_id, exit_params) = self.new_block(&pre_names);

        // jump into head with current env
        self.set_term(Term::Jmp(head_id, pre_regs));

        // head: evaluate condition, branch to body or exit
        self.enter_block(head_id, &pre_names, &head_params);
        let cond = cond_f(self)?;
        let head_env = self.snapshot_env();
        let head_regs: Vec<Reg> = head_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(cond, body_id, head_regs.clone(), exit_id, head_regs));

        // body: run, then jump back to head. break/continue target head/exit.
        self.enter_block(body_id, &pre_names, &body_params);
        self.loops.push((head_id, exit_id, pre_names.clone()));
        let r = body_f(self);
        self.loops.pop();
        r?;
        if !self.terminated {
            // Only the pre-loop variables are block params; drop any vars introduced inside
            // the body so the back-edge arity matches the head block.
            let body_regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Jmp(head_id, body_regs));
        }
        // exit: enter_block resets env to exactly the pre-loop variables.
        self.enter_block(exit_id, &pre_names, &exit_params);
        Ok(())
    }

    /// `for var in start..end { body }` with correct `continue` semantics: a `continue` jumps
    /// to a *latch* block that performs `var = var + 1`, then re-tests at the head. `break`
    /// jumps to the exit. Threads the whole env through head/latch/exit block params.
    pub fn for_range<FC, FB>(&mut self, var: &str, start: Reg, mut cond_f: FC, mut body_f: FB) -> Result<(), SsaError>
    where
        FC: FnMut(&mut FnBuilder) -> Result<Reg, SsaError>,
        FB: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        self.env.insert(String::from(var), start);
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (head_id, head_params) = self.new_block(&pre_names);
        let (body_id, body_params) = self.new_block(&pre_names);
        let (latch_id, latch_params) = self.new_block(&pre_names);
        let (exit_id, exit_params) = self.new_block(&pre_names);

        self.set_term(Term::Jmp(head_id, pre_regs));

        self.enter_block(head_id, &pre_names, &head_params);
        let cond = cond_f(self)?;
        let head_env = self.snapshot_env();
        let head_regs: Vec<Reg> = head_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(cond, body_id, head_regs.clone(), exit_id, head_regs));

        // body: run; at end (and on `continue`) fall into latch.
        self.enter_block(body_id, &pre_names, &body_params);
        self.loops.push((latch_id, exit_id, pre_names.clone()));
        let r = body_f(self);
        self.loops.pop();
        r?;
        if !self.terminated {
            let body_env = self.snapshot_env();
            let body_regs: Vec<Reg> = body_env.iter().map(|(_, _, r)| *r).collect();
            self.set_term(Term::Jmp(latch_id, body_regs));
        }

        // latch: var = var + 1; jump head
        self.enter_block(latch_id, &pre_names, &latch_params);
        let cur = *self.env.get(var).ok_or_else(|| SsaError::Msg(alloc::format!("for: missing `{}`", var)))?;
        let one = self.fresh(Ty::I64);
        self.push(Inst::I64(one, 1));
        let ni = self.fresh(Ty::I64);
        self.push(Inst::Bin(ni, BinOp::Add, cur, one));
        self.env.insert(String::from(var), ni);
        let latch_env = self.snapshot_env();
        let latch_regs: Vec<Reg> = latch_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Jmp(head_id, latch_regs));

        self.enter_block(exit_id, &pre_names, &exit_params);
        Ok(())
    }

    /// C-style `for init; cond; post { body }` with correct `continue` semantics: a
    /// `continue` jumps to a *latch* block that runs `post`, then re-tests at the head.
    /// `break` jumps to the exit. Threads the whole env through head/latch/exit params.
    pub fn for_loop<FC, FP, FB>(
        &mut self,
        mut cond_f: FC,
        mut post_f: FP,
        mut body_f: FB,
    ) -> Result<(), SsaError>
    where
        FC: FnMut(&mut FnBuilder) -> Result<Reg, SsaError>,
        FP: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
        FB: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (head_id, head_params) = self.new_block(&pre_names);
        let (body_id, body_params) = self.new_block(&pre_names);
        let (latch_id, latch_params) = self.new_block(&pre_names);
        let (exit_id, exit_params) = self.new_block(&pre_names);

        self.set_term(Term::Jmp(head_id, pre_regs));

        self.enter_block(head_id, &pre_names, &head_params);
        let cond = cond_f(self)?;
        let head_env = self.snapshot_env();
        let head_regs: Vec<Reg> = head_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(cond, body_id, head_regs.clone(), exit_id, head_regs));

        self.enter_block(body_id, &pre_names, &body_params);
        self.loops.push((latch_id, exit_id, pre_names.clone()));
        let r = body_f(self);
        self.loops.pop();
        r?;
        if !self.terminated {
            let body_env = self.snapshot_env();
            let body_regs: Vec<Reg> = body_env.iter().map(|(_, _, r)| *r).collect();
            self.set_term(Term::Jmp(latch_id, body_regs));
        }

        self.enter_block(latch_id, &pre_names, &latch_params);
        post_f(self)?;
        if !self.terminated {
            let latch_env = self.snapshot_env();
            let latch_regs: Vec<Reg> = latch_env.iter().map(|(_, _, r)| *r).collect();
            self.set_term(Term::Jmp(head_id, latch_regs));
        }

        self.enter_block(exit_id, &pre_names, &exit_params);
        Ok(())
    }

    /// Emit a `return` of `reg`, finishing `cur` and marking it terminated.
    pub fn ret(&mut self, reg: Reg) {
        self.set_term(Term::Ret(reg));
    }

    /// Whether the current block already has a terminator.
    pub fn is_terminated(&self) -> bool {
        self.terminated
    }

    /// Emit `break`: jump to the innermost loop's exit block (threading current env).
    pub fn break_loop(&mut self) -> Result<(), SsaError> {
        let (_, exit, names) = self.loops.last().cloned().ok_or_else(|| SsaError::Msg("break outside loop".into()))?;
        let mut regs = Vec::with_capacity(names.len());
        for (n, _) in &names { regs.push(*self.env.get(n).ok_or_else(|| SsaError::Msg(alloc::format!("break: missing `{}`", n)))?); }
        self.set_term(Term::Jmp(exit, regs));
        Ok(())
    }

    /// Emit `continue`: jump back to the innermost loop's head (threading current env).
    pub fn continue_loop(&mut self) -> Result<(), SsaError> {
        let (head, _, names) = self.loops.last().cloned().ok_or_else(|| SsaError::Msg("continue outside loop".into()))?;
        let mut regs = Vec::with_capacity(names.len());
        for (n, _) in &names { regs.push(*self.env.get(n).ok_or_else(|| SsaError::Msg(alloc::format!("continue: missing `{}`", n)))?); }
        self.set_term(Term::Jmp(head, regs));
        Ok(())
    }

    fn enter_block(&mut self, id: BlockId, names: &[(String, Ty)], params: &[Reg]) {
        self.cur = id;
        self.terminated = false;
        self.set_env_regs(names, params);
    }

    /// Set the terminator of `cur` (replacing the placeholder `Halt`). Panics in debug if
    /// already terminated (a frontend bug).
    fn set_term(&mut self, t: Term) {
        debug_assert!(!self.terminated, "block already terminated");
        self.blocks[self.cur as usize].term = t;
        self.terminated = true;
    }

    /// Finish: ensure the last block ends in `Halt` if it fell through, and return the Func.
    pub fn finish(mut self) -> Func {
        if !self.terminated {
            // fell through: return unit (`Halt`)
            self.blocks[self.cur as usize].term = Term::Halt;
        }
        Func { name: self.name, blocks: self.blocks, types: self.types }
    }
}

/// Declare + define functions in order (entry `main` becomes index 0).
pub struct ProgramBuilder {
    funcs: Vec<Func>,
}

impl ProgramBuilder {
    pub fn new() -> Self {
        ProgramBuilder { funcs: Vec::new() }
    }
    pub fn add(&mut self, f: Func) -> u16 {
        let i = self.funcs.len() as u16;
        self.funcs.push(f);
        i
    }
    /// Reorder so `main` (or 0) is func 0 and remap call targets.
    pub fn build(mut self) -> Result<Program, String> {
        if self.funcs.is_empty() {
            return Err("no functions".into());
        }
        let main_pos = self.funcs.iter().position(|f| f.name == "main").unwrap_or(0);
        if main_pos != 0 {
            let mut order: Vec<usize> = Vec::with_capacity(self.funcs.len());
            order.push(main_pos);
            for i in 0..self.funcs.len() {
                if i != main_pos {
                    order.push(i);
                }
            }
            let mut remap = alloc::vec![0u16; self.funcs.len()];
            for (new_i, &old_i) in order.iter().enumerate() {
                remap[old_i] = new_i as u16;
            }
            let mut reordered = Vec::with_capacity(self.funcs.len());
            for &old_i in &order {
                let mut f = self.funcs[old_i].clone();
                for b in &mut f.blocks {
                    for ins in &mut b.insts {
                        match ins {
                            Inst::Call(_, t, _) => *t = remap[*t as usize],
                            Inst::MakeClosure(_, t, _) => *t = remap[*t as usize],
                            _ => {}
                        }
                    }
                }
                reordered.push(f);
            }
            self.funcs = reordered;
        }
        Ok(Program { funcs: self.funcs })
    }
}

impl Default for ProgramBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use super::*;

    #[test]
    fn straight_line_arithmetic() {
        // func main() { print(1 + 2 * 3) }
        let mut f = FnBuilder::new("main", &[]);
        let one = f.const_i64(1);
        let two = f.const_i64(2);
        let three = f.const_i64(3);
        let m = f.bin(BinOp::Mul, two, three);
        let s = f.bin(BinOp::Add, one, m);
        f.print(s);
        let func = f.finish();
        let mut pb = ProgramBuilder::new();
        pb.add(func);
        let prog = pb.build().unwrap();
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["7".to_string()]);
    }

    #[test]
    fn if_else_merges_via_block_params() {
        // func main() { let s = 0; if 1 < 2 { s = 10 } else { s = 20 } print(s) }
        let mut f = FnBuilder::new("main", &[]);
        let zero = f.const_i64(0);
        f.define("s", zero);
        let one = f.const_i64(1);
        let two = f.const_i64(2);
        let cond = f.bin(BinOp::Lt, one, two);
        f.if_else(
            cond,
            |b| {
                let v = b.const_i64(10);
                b.define("s", v);
                Ok(())
            },
            |b| {
                let v = b.const_i64(20);
                b.define("s", v);
                Ok(())
            },
        )
        .unwrap();
        let s = f.load("s").unwrap();
        f.print(s);
        let func = f.finish();
        let mut pb = ProgramBuilder::new();
        pb.add(func);
        let prog = pb.build().unwrap();
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["10".to_string()]);
    }

    #[test]
    fn while_loop_sums() {
        // func main() { let s = 0; let i = 1; while i <= 10 { s = s + i; i = i + 1 } print(s) }
        let mut f = FnBuilder::new("main", &[]);
        let zero = f.const_i64(0);
        f.define("s", zero);
        let one = f.const_i64(1);
        f.define("i", one);
        f.while_loop(
            |b| {
                let i = b.load("i")?;
                let ten = b.const_i64(10);
                Ok(b.bin(BinOp::Le, i, ten))
            },
            |b| {
                let s = b.load("s")?;
                let i = b.load("i")?;
                let ns = b.bin(BinOp::Add, s, i);
                b.define("s", ns);
                let i2 = b.load("i")?;
                let one = b.const_i64(1);
                let ni = b.bin(BinOp::Add, i2, one);
                b.define("i", ni);
                Ok(())
            },
        )
        .unwrap();
        let s = f.load("s").unwrap();
        f.print(s);
        let func = f.finish();
        let mut pb = ProgramBuilder::new();
        pb.add(func);
        let prog = pb.build().unwrap();
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["55".to_string()]);
    }

    #[test]
    fn recursion_via_calls() {
        // func fact(n) { if n <= 1 { return 1 } return n * fact(n-1) }
        // func main() { print(fact(6)) }
        // declare fact first
        let mut pb = ProgramBuilder::new();
        // build fact with an assumed index 0; we'll place main after but build() reorders.
        // Build: fact at index 0, main at index 1 (call target 0).
        let mut f = FnBuilder::new("fact", &[("n", Ty::I64)]);
        let n = f.load("n").unwrap();
        let one = f.const_i64(1);
        let cond = f.bin(BinOp::Le, n, one);
        // if n<=1 { ret 1 } else { }  -> use if_else with early returns is awkward; instead
        // build a plain `if` by branching manually:
        // We'll use if_else with then=ret 1, else=compute. But join still needs a term.
        f.if_else(
            cond,
            |b| {
                let one = b.const_i64(1);
                b.ret(one);
                Ok(())
            },
            |b| {
                let n = b.load("n")?;
                let one = b.const_i64(1);
                let nm1 = b.bin(BinOp::Sub, n, one);
                let r = b.call(0, &[nm1], Ty::I64);
                let n2 = b.load("n")?;
                let prod = b.bin(BinOp::Mul, n2, r);
                b.ret(prod);
                Ok(())
            },
        )
        .unwrap();
        // join block is unreachable (both arms return); give it a Halt term via finish.
        let fact = f.finish();
        pb.add(fact); // index 0

        let mut m = FnBuilder::new("main", &[]);
        let six = m.const_i64(6);
        let r = m.call(0, &[six], Ty::I64);
        m.print(r);
        pb.add(m.finish()); // index 1 -> build() makes main index 0, remaps call to fact

        let prog = pb.build().unwrap();
        assert_eq!(prog.funcs[0].name, "main");
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["720".to_string()]);
    }
}


/// Convert an SSA value to a Nodule cross-domain value (scalars by value; strings/objs as
/// a simple int placeholder — the shared heap is materialised by the Nodule for objects).
/// Marshal an `SVal` into a Nodule `V`, allocating list/dict objects on domain `dom`'s heap
/// (with a self-describing byte encoding so the receiver can rebuild it).
fn sval_to_nodule(nod: &mut crate::nodule::Nodule, dom: usize, v: &SVal) -> crate::nodule::V {
    use crate::nodule::V;
    match v {
        SVal::Int(i) => V::Int(*i),
        SVal::Bool(b) => V::Bool(*b),
        SVal::Str(s) => {
            let h = nod.str_new(dom, s.as_bytes());
            match h { Some(h) => V::Obj(h), None => V::Int(0) }
        }
        SVal::List(items) | SVal::Tuple(items) => {
            let (data, kids) = encode_container(nod, dom, items);
            let tag = if matches!(v, SVal::Tuple(_)) { crate::managed::tags::TUPLE } else { crate::managed::tags::LIST };
            match nod.heap_alloc(dom, tag, kids.clone()) {
                Some(h) => { nod.set_obj(dom, h, data, kids); V::Obj(h) }
                None => V::Int(0),
            }
        }
        SVal::Dict(kv) => {
            let mut flat: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
            let mut kinds: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
            for (k, val) in kv { flat.push(k.clone()); flat.push(val.clone()); }
            let (data, kids) = encode_container(nod, dom, &flat);
            // Store pair count in a leading marker so the receiver knows it's a dict.
            let mut d = alloc::vec::Vec::with_capacity(data.len() + 1);
            d.push(b'D');
            d.extend_from_slice(&data);
            let _ = kinds;
            match nod.heap_alloc(dom, crate::managed::tags::DICT, kids.clone()) {
                Some(h) => { nod.set_obj(dom, h, d, kids); V::Obj(h) }
                None => V::Int(0),
            }
        }
        other => {
            // Fallbacks: render as a string.
            let h = nod.str_new(dom, other.show().as_bytes());
            match h { Some(h) => V::Obj(h), None => V::Int(0) }
        }
    }
}

/// Encode a flat list of SVal into (payload bytes, heap child handles). Each element is stored
/// as a tag byte + inline scalar or a child handle index. Nested containers become children.
fn encode_container(nod: &mut crate::nodule::Nodule, dom: usize, items: &[SVal]) -> (alloc::vec::Vec<u8>, alloc::vec::Vec<crate::managed::Handle>) {
    let mut kids: alloc::vec::Vec<crate::managed::Handle> = alloc::vec::Vec::new();
    let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for it in items {
        match it {
            SVal::Int(i) => { out.push(0); out.extend_from_slice(&i.to_le_bytes()); }
            SVal::Bool(b) => { out.push(1); out.push(if *b { 1 } else { 0 }); }
            SVal::Str(s) => { out.push(2); let bh = nod.str_new(dom, s.as_bytes()); let h = bh.unwrap_or(crate::managed::Handle(0)); let idx = kids.len() as u32; kids.push(h); out.extend_from_slice(&idx.to_le_bytes()); }
            SVal::List(xs) | SVal::Tuple(xs) => {
                let (data, ck) = encode_container(nod, dom, xs);
                let tag = if matches!(it, SVal::Tuple(_)) { crate::managed::tags::TUPLE } else { crate::managed::tags::LIST };
                let h = nod.heap_alloc(dom, tag, ck.clone()).unwrap_or(crate::managed::Handle(0));
                nod.set_obj(dom, h, data, ck);
                let idx = kids.len() as u32; kids.push(h); out.push(3); out.extend_from_slice(&idx.to_le_bytes());
            }
            SVal::Dict(kv) => {
                let mut flat: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
                for (k, v) in kv { flat.push(k.clone()); flat.push(v.clone()); }
                let (data, ck) = encode_container(nod, dom, &flat);
                let mut d = alloc::vec::Vec::with_capacity(data.len() + 1); d.push(b'D'); d.extend_from_slice(&data);
                let h = nod.heap_alloc(dom, crate::managed::tags::DICT, ck.clone()).unwrap_or(crate::managed::Handle(0));
                nod.set_obj(dom, h, d, ck);
                let idx = kids.len() as u32; kids.push(h); out.push(4); out.extend_from_slice(&idx.to_le_bytes());
            }
            other => { let s = other.show(); let h = nod.str_new(dom, s.as_bytes()).unwrap_or(crate::managed::Handle(0)); let idx = kids.len() as u32; kids.push(h); out.push(2); out.extend_from_slice(&idx.to_le_bytes()); }
        }
    }
    (out, kids)
}

/// Decode a Nodule `V` back into an `SVal`, rebuilding containers from the heap encoding.
fn nodule_to_sval(nod: &crate::nodule::Nodule, dom: usize, v: &crate::nodule::V) -> SVal {
    use crate::nodule::V;
    match v {
        V::Int(i) => SVal::Int(*i),
        V::Bool(b) => SVal::Bool(*b),
        V::Str(s) => SVal::Str(s.clone()),
        V::Obj(h) => decode_obj(nod, dom, *h),
        V::Ref(r) => decode_obj(nod, r.dom, r.handle),
        V::Result { ok, payload } => SVal::Res { ok: *ok, payload: alloc::boxed::Box::new(nodule_to_sval(nod, dom, payload)) },
    }
}

fn decode_obj(nod: &crate::nodule::Nodule, dom: usize, h: crate::managed::Handle) -> SVal {
    let tag = nod.obj_tag(dom, h);
    match tag {
        Some(t) if t == crate::nodule::STR_TAG => SVal::Str(String::from_utf8_lossy(&nod.str_get(dom, h)).into_owned()),
        _ => {
            let data = match nod.obj_data(dom, h) { Some(d) => d.to_vec(), None => return SVal::Unit };
            if data.is_empty() { return SVal::List(alloc::vec::Vec::new()); }
            let is_dict = data[0] == b'D';
            let body = if is_dict { &data[1..] } else { &data[..] };
            let items = decode_container(nod, dom, h, body);
            if is_dict {
                let mut kv = alloc::vec::Vec::new();
                let mut i = 0; while i + 1 < items.len() { kv.push((items[i].clone(), items[i + 1].clone())); i += 2; }
                SVal::Dict(kv)
            } else if tag == Some(crate::managed::tags::TUPLE) { SVal::Tuple(items) } else { SVal::List(items) }
        }
    }
}

fn decode_container(nod: &crate::nodule::Nodule, dom: usize, parent: crate::managed::Handle, body: &[u8]) -> alloc::vec::Vec<SVal> {
    if body.len() < 4 { return alloc::vec::Vec::new(); }
    let n = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
    let kids = nod.obj_children(dom, parent);
    let mut out = alloc::vec::Vec::with_capacity(n);
    let mut p = 4;
    for _ in 0..n {
        if p >= body.len() { break; }
        let kind = body[p]; p += 1;
        match kind {
            0 => { if p + 8 <= body.len() { out.push(SVal::Int(i64::from_le_bytes(body[p..p+8].try_into().unwrap()))); p += 8; } }
            1 => { if p < body.len() { out.push(SVal::Bool(body[p] != 0)); p += 1; } }
            2 | 3 | 4 => {
                if p + 4 <= body.len() {
                    let idx = u32::from_le_bytes(body[p..p+4].try_into().unwrap()) as usize; p += 4;
                    if let Some(&ch) = kids.get(idx) { out.push(decode_obj(nod, dom, ch)); } else { out.push(SVal::Unit); }
                }
            }
            _ => break,
        }
    }
    out
}

fn sval_to_v(v: SVal) -> crate::nodule::V {
    match v {
        SVal::Int(i) => crate::nodule::V::Int(i),
        SVal::Bool(b) => crate::nodule::V::Int(if b { 1 } else { 0 }),
        SVal::Str(_) => crate::nodule::V::Int(0),
        SVal::Unit => crate::nodule::V::Int(0),
        _ => crate::nodule::V::Int(0),
    }
}
fn v_to_sval(v: crate::nodule::V) -> SVal {
    match v {
        crate::nodule::V::Int(i) => SVal::Int(i),
        _ => SVal::Int(0),
    }
}
