//! Pluggable **code-generation backends** — the seam that makes the compiler
//! *multi-backend by design*.
//!
//! Every language lowers to the shared, stack-based [`crate::ir::Program`]. A [`Backend`]
//! turns that program into target bytes. The IR is deliberately independent of any one
//! backend's internal representation (it is NOT cranelift IR), so backends are swappable:
//!
//!   * [`crate::backend_native::CraneliftBackend`] — native x86-64 machine code via
//!     cranelift (the production path; wraps the existing `jit::compile_program`),
//!   * [`crate::backend_wasm::WasmBackend`] — WebAssembly (the `.wasm` stack machine maps
//!     almost 1:1 to our stack IR), so the same programs target the browser / edge / WASI.
//!
//! Adding a target = pick a `Backend` (codegen) + an [`Output`] format. Runtime services
//! (GC, strings, domains, builtins) live in `Nodule`/`Services`, so a backend only needs to
//! emit code that *calls* them — it never re-implements language semantics.

use crate::ir::Program;
use alloc::string::String;
use alloc::vec::Vec;

/// What a `Backend` produces, plus how to run it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Raw native machine code (the JIT blob: `fn(...) -> i64`, mapped executable by the
    /// host). This is what `earthvm` runs in-process.
    Native,
    /// A WebAssembly binary module (`.wasm`).
    Wasm,
}

/// How a backend executes / is deployed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// Just-in-time: bytes are executable code the host runs in-process.
    Jit,
    /// Ahead-of-time: bytes are a portable image shipped to the target.
    Aot,
}

/// A code-generation backend for the shared IR.
pub trait Backend {
    /// Stable id (`"cranelift-x86_64"`, `"wasm32"`, …).
    fn id(&self) -> &'static str;
    /// The output kind this backend emits.
    fn output(&self) -> Output;
    /// Default execution tier.
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    /// The set of IR instructions this backend can encode. (The shared IR has 49 ops; a
    /// backend advertises the subset it implements so the framework can fall back cleanly.)
    fn supports(&self, instr: &crate::ir::Instr) -> bool;
    /// Whole-program support check (defaults to "every instruction supported").
    fn supports_program(&self, p: &Program) -> bool {
        p.funcs.iter().all(|f| f.code.iter().all(|i| self.supports(i)))
    }
    /// Compile a program to this backend's bytes.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String>;
}

/// The set of registered backends + selection helpers.
pub struct Backends {
    list: Vec<alloc::boxed::Box<dyn Backend>>,
}

impl Backends {
    pub fn new() -> Self {
        Backends { list: Vec::new() }
    }
    pub fn register(&mut self, b: alloc::boxed::Box<dyn Backend>) {
        self.list.push(b);
    }
    pub fn get(&self, id: &str) -> Option<&dyn Backend> {
        self.list.iter().find(|b| b.id() == id).map(|b| &**b)
    }
    pub fn by_output(&self, o: Output) -> Option<&dyn Backend> {
        self.list.iter().find(|b| b.output() == o).map(|b| &**b)
    }
    pub fn ids(&self) -> Vec<&'static str> {
        self.list.iter().map(|b| b.id()).collect()
    }
    /// Pick the first backend that can compile `p` for output `o` (fallback across backends).
    pub fn select(&self, o: Output, p: &Program) -> Option<&dyn Backend> {
        self.list
            .iter()
            .find(|b| b.output() == o && b.supports_program(p))
            .map(|b| &**b)
    }
    /// The default set the CLI/`lib` use: native cranelift + wasm.
    pub fn default_set() -> Self {
        let mut s = Self::new();
        s.register(alloc::boxed::Box::new(crate::backend_native::CraneliftBackend));
        s.register(alloc::boxed::Box::new(crate::backend_wasm::WasmBackend));
        s
    }
}
impl Default for Backends {
    fn default() -> Self {
        Self::default_set()
    }
}

/// Convenience: compile a shared-IR program to a given `Output` using the default set.
pub fn compile_to(p: &Program, out: Output) -> Result<Vec<u8>, String> {
    let b = Backends::default_set();
    let be = b
        .select(out, p)
        .ok_or_else(|| alloc::format!("no backend supports this program for {:?}", out))?;
    be.compile(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{compile_golike_program, Instr};

    fn fact_program() -> Program {
        compile_golike_program("func fact(n) { if n <= 1 { return 1 }\nreturn n * fact(n - 1) }\nfunc main() { print(fact(6)) }")
            .unwrap()
    }

    #[test]
    fn default_set_has_both_backends() {
        let b = Backends::default_set();
        assert!(b.get("cranelift-x86_64").is_some());
        assert!(b.get("wasm32").is_some());
        assert!(b.by_output(Output::Native).is_some());
        assert!(b.by_output(Output::Wasm).is_some());
    }

    #[test]
    fn compiles_factorial_to_native_and_wasm() {
        let p = fact_program();
        let native = compile_to(&p, Output::Native).expect("native");
        assert!(!native.is_empty());
        let wasm = compile_to(&p, Output::Wasm).expect("wasm");
        assert_eq!(&wasm[0..4], b"\0asm", "wasm magic");
        let names = crate::wasm::export_names(&wasm).expect("parse exports");
        assert!(names.iter().any(|n| n == "main"), "exports main: {:?}", names);
    }

    #[test]
    fn wasm_backend_advertises_a_subset() {
        let b = crate::backend_wasm::WasmBackend;
        assert!(b.supports(&Instr::PushInt(1)));
        assert!(b.supports(&Instr::Add));
        assert!(b.supports(&Instr::Print));
        // Genuinely unsupported (no wasm mapping yet): actors / generators.
        assert!(!b.supports(&Instr::Recv));
        assert!(!b.supports(&Instr::Alloc(0, 0)));
    }

    #[test]
    fn wasm_compiles_loops_and_recursion() {
        let loop_p = compile_golike_program(
            "func main() { let i = 0\nlet s = 0\nwhile i < 5 { s = s + i * i\ni = i + 1 }\nprint(s) }",
        )
        .unwrap();
        let w = compile_to(&loop_p, Output::Wasm).expect("wasm loop");
        assert_eq!(&w[0..4], b"\0asm");
        assert!(crate::backend_wasm::WasmBackend.supports_program(&loop_p));
        assert!(crate::wasm::export_names(&w).unwrap().iter().any(|n| n == "main"));

        let fact = fact_program();
        let w = compile_to(&fact, Output::Wasm).expect("wasm fact");
        assert_eq!(&w[0..4], b"\0asm");
    }

    #[test]
    fn wasm_rejects_unsupported_program () {
        // An object/GC program is outside the wasm subset; `select` finds no wasm backend.
        let p = compile_golike_program("func main() { let v = vec_new(0)\nv.push(1) }").unwrap();
        assert!(!crate::backend_wasm::WasmBackend.supports_program(&p));
        assert!(compile_to(&p, Output::Wasm).is_err());
        // ...but the native cranelift backend still handles it.
        assert!(compile_to(&p, Output::Native).is_ok());
    }

    #[test]
    fn native_backend_emits_elf() {
        let p = fact_program();
        let elf = compile_to(&p, Output::Native).expect("native");
        assert_eq!(&elf[0..4], b"\x7fELF", "ELF magic");
    }
}
