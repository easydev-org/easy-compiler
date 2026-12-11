//! Unified lowering infrastructure: the **one** path from a typed AST to the shared
//! [`crate::ir`] stack IR.
//!
//! Every language in the family keeps exactly two language-specific pieces:
//!   * its **parser** (surface syntax → AST), and
//!   * its **checker** (types / ownership / effects / …),
//! and then calls into this module to `lower()` its AST to `ir::Program`. From there the
//! *same* three engines run every language:
//!   * `ir::Interp` (tree/bytecode interpreter on the shared `Nodule` runtime),
//!   * `jit::compile_program` (cranelift → native ELF),
//!   * `backend_wasm` (portable `.wasm`).
//!
//! This module provides a [`Lowerer`] that owns the function table, the operand-stack
//! discipline, label fixups, and the slot/local model, so language frontends express only
//! their *semantics* (statements, expressions, builtins) rather than re-implementing IR
//! emission. It is deliberately small and `no_std`.

use crate::ir::{B, Func, Instr, Program};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// A single function body being lowered. Operand-stack discipline mirrors the IR
/// interpreter: expressions push exactly one value; statements leave the stack balanced.
pub struct FnBuilder {
    pub code: Vec<Instr>,
    /// named local slot -> slot index (also the function's `nlocals` upper bound).
    slots: BTreeMap<String, u16>,
    /// next free slot index.
    next_slot: u16,
    /// pending forward jumps to patch: (instruction index, target label).
    fixups: Vec<(usize, u32)>,
    /// label -> program counter, filled as labels are bound.
    labels: BTreeMap<u32, u32>,
    /// loop context: (break label, continue label).
    loops: Vec<(u32, u32)>,
    /// next label id.
    next_label: u32,
}

impl FnBuilder {
    pub fn new() -> Self {
        FnBuilder {
            code: Vec::new(),
            slots: BTreeMap::new(),
            next_slot: 0,
            fixups: Vec::new(),
            labels: BTreeMap::new(),
            loops: Vec::new(),
            next_label: 0,
        }
    }

    /// Allocate (or reuse) a named local slot.
    pub fn slot(&mut self, name: &str) -> u16 {
        if let Some(s) = self.slots.get(name) {
            return *s;
        }
        let s = self.next_slot;
        self.next_slot += 1;
        self.slots.insert(String::from(name), s);
        s
    }

    /// Reserve `n` fresh, contiguous, *anonymous* slots (array/struct storage). Returns base.
    pub fn reserve(&mut self, n: u16) -> u16 {
        let base = self.next_slot;
        self.next_slot += n;
        base
    }

    pub fn nlocals(&self) -> u16 {
        self.next_slot
    }

    // ---- raw emission ----

    pub fn emit(&mut self, i: Instr) -> usize {
        self.code.push(i);
        self.code.len() - 1
    }

    pub fn here(&self) -> u32 {
        self.code.len() as u32
    }

    // ---- label / control-flow ----

    pub fn fresh_label(&mut self) -> u32 {
        let l = self.next_label;
        self.next_label += 1;
        l
    }

    pub fn bind(&mut self, label: u32) {
        self.labels.insert(label, self.here());
    }

    /// Emit a jump to `label` (patched by [`finish`]).
    pub fn jump(&mut self, label: u32) {
        let at = self.emit(Instr::Jmp(0));
        self.fixups.push((at, label));
    }

    /// Emit "pop cond; jump if falsey to `label`" (patched by [`finish`]).
    pub fn jump_if_false(&mut self, label: u32) {
        let at = self.emit(Instr::Jz(0));
        self.fixups.push((at, label));
    }

    pub fn push_loop(&mut self, brk: u32, cont: u32) {
        self.loops.push((brk, cont));
    }
    pub fn pop_loop(&mut self) {
        self.loops.pop();
    }
    pub fn cur_loop(&self) -> Option<(u32, u32)> {
        self.loops.last().copied()
    }

    // ---- locals ----

    /// `name = <value on stack>` : stash top into the slot, leaving the stack balanced.
    pub fn store(&mut self, name: &str) {
        let s = self.slot(name);
        self.emit(Instr::Stash(s));
        self.emit(Instr::Pop);
    }

    /// Push the current value of local `name`.
    pub fn load(&mut self, name: &str) {
        let s = self.slot(name);
        self.emit(Instr::Load(s));
    }

    /// Declare `name` initialized to the value on the stack (keeps it on the stack? no —
    /// stashes and pops).
    pub fn declare(&mut self, name: &str) {
        self.store(name);
    }

    // ---- values ----

    pub fn int(&mut self, v: i64) {
        self.emit(Instr::PushInt(v));
    }
    pub fn bool(&mut self, v: bool) {
        self.emit(Instr::PushBool(v));
    }
    pub fn str_lit(&mut self, s: &str) {
        self.emit(Instr::StrLit(String::from(s)));
    }
    pub fn builtin(&mut self, b: B, argc: u8) {
        self.emit(Instr::CallB(b, argc));
    }

    /// Finish the function: patch all label fixups and append the terminal `Halt`.
    /// Returns (code, nlocals).
    pub fn finish(mut self) -> (Vec<Instr>, u16) {
        // patch jumps
        for (at, label) in core::mem::take(&mut self.fixups) {
            let target = *self.labels.get(&label).unwrap_or(&(self.code.len() as u32)) as u32;
            match &mut self.code[at] {
                Instr::Jmp(t) | Instr::Jz(t) => *t = target,
                _ => {}
            }
        }
        self.code.push(Instr::Halt);
        (self.code, self.next_slot)
    }
}

impl Default for FnBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Assemble a full [`Program`] from per-function builders. The entry function (named
/// `main`, or index 0) must be first so all engines agree `funcs[0]` is the entry.
pub struct ProgramBuilder {
    funcs: Vec<(String, u8, Vec<Instr>, u16)>,
    index: BTreeMap<String, u16>,
}

impl ProgramBuilder {
    pub fn new() -> Self {
        ProgramBuilder { funcs: Vec::new(), index: BTreeMap::new() }
    }

    /// Append a function; returns its index (call targets must be known up front, so call
    /// `declare` for all functions first, then `define` them in the same order).
    pub fn declare(&mut self, name: &str, nparams: u8) -> u16 {
        let idx = self.funcs.len() as u16;
        self.funcs.push((String::from(name), nparams, Vec::new(), 0));
        self.index.insert(String::from(name), idx);
        idx
    }

    pub fn index_of(&self, name: &str) -> Option<u16> {
        self.index.get(name).copied()
    }

    pub fn define(&mut self, idx: u16, code: Vec<Instr>, nlocals: u16) {
        let f = &mut self.funcs[idx as usize];
        f.2 = code;
        f.3 = nlocals;
    }

    /// Build the final `Program`, guaranteeing the entry (`main`, else 0) is function 0.
    pub fn build(mut self) -> Result<Program, String> {
        if self.funcs.is_empty() {
            return Err("no functions in program".into());
        }
        let main_pos = self.funcs.iter().position(|f| f.0 == "main").unwrap_or(0);
        if main_pos != 0 {
            // reorder so entry is index 0, remapping func indices in Call/CallB-instrs.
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
                let (name, np, mut code, nl) = self.funcs[old_i].clone();
                for ins in &mut code {
                    if let Instr::Call(t, _) = ins {
                        *t = remap[*t as usize];
                    }
                }
                reordered.push((name, np, code, nl));
            }
            self.funcs = reordered;
        }
        // sanity: every function ends in Halt (functions with `Return` may end early, which
        // is fine; ensure at least an explicit terminator is present).
        let funcs = self
            .funcs
            .into_iter()
            .map(|(name, nparams, code, nlocals)| Func { name, nparams, nlocals, code })
            .collect();
        Ok(Program { funcs })
    }
}

impl Default for ProgramBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::string::ToString;
    use super::*;
    use crate::managed::GcPolicy;

    fn run_interp(p: Program) -> Vec<String> {
        let mut it = crate::ir::Interp::new(10_000_000);
        let id = it.spawn_program("t", GcPolicy::MarkSweep, p);
        it.run().unwrap();
        it.output(id)
    }

    #[test]
    fn builder_emits_arithmetic() {
        // func main() { print(1 + 2 * 3) }
        let mut b = FnBuilder::new();
        b.int(1);
        b.int(2);
        b.int(3);
        b.emit(Instr::Mul);
        b.emit(Instr::Add);
        b.emit(Instr::Print);
        let (code, nl) = b.finish();
        let mut pb = ProgramBuilder::new();
        let m = pb.declare("main", 0);
        pb.define(m, code, nl);
        let prog = pb.build().unwrap();
        assert_eq!(run_interp(prog), vec!["7".to_string()]);
    }

    #[test]
    fn builder_control_flow_loop() {
        // sum 1..=10 = 55
        let mut b = FnBuilder::new();
        b.int(0);
        b.declare("s");
        b.int(1);
        b.declare("i");
        let (top, end) = (b.fresh_label(), b.fresh_label());
        b.bind(top);
        b.load("i");
        b.int(10);
        b.emit(Instr::Le);
        b.jump_if_false(end);
        b.load("s");
        b.load("i");
        b.emit(Instr::Add);
        b.declare("s");
        b.load("i");
        b.int(1);
        b.emit(Instr::Add);
        b.declare("i");
        b.jump(top);
        b.bind(end);
        b.load("s");
        b.emit(Instr::Print);
        let (code, nl) = b.finish();
        let mut pb = ProgramBuilder::new();
        let m = pb.declare("main", 0);
        pb.define(m, code, nl);
        assert_eq!(run_interp(pb.build().unwrap()), vec!["55".to_string()]);
    }
}
