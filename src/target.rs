//! Pluggable **code-generation backends** for the canonical SSA IR — the seam that makes
//! the compiler *multi-backend by design*.
//!
//! Every language lowers to the shared [`crate::ssa::Program`]. A [`Backend`] turns that
//! program into target bytes:
//!
//!   * [`crate::ssa_native`] — native x86-64 machine code / ELF via cranelift,
//!   * [`crate::ssa_wasm`] — portable WebAssembly (`.wasm`).
//!
//! Adding a target = pick a `Backend` + an [`Output`] format. The legacy stack-IR backends
//! (`backend_native`, `backend_wasm`) have been retired in favour of these SSA backends.

use crate::ssa::Program;
use alloc::string::String;
use alloc::vec::Vec;

/// What a `Backend` produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Native x86-64 machine code, framed as an ELF image.
    Native,
    /// A WebAssembly binary module (`.wasm`).
    Wasm,
}

/// How a backend executes / is deployed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Jit,
    Aot,
}

/// A code-generation backend for the canonical SSA IR.
pub trait Backend {
    fn id(&self) -> &'static str;
    fn output(&self) -> Output;
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    /// Can this backend encode the whole program?
    fn supports_program(&self, p: &Program) -> bool;
    /// Compile a program to this backend's bytes.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String>;
}

/// Native backend: SSA → cranelift → x86-64 machine code, framed as an ELF.
pub struct NativeSsaBackend;
impl Backend for NativeSsaBackend {
    fn id(&self) -> &'static str {
        "ssa-native-x86_64"
    }
    fn output(&self) -> Output {
        Output::Native
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supports_program(&self, _p: &Program) -> bool {
        true
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        crate::ssa_native::compile_program_elf(program)
    }
}

/// WebAssembly backend: SSA → `.wasm`.
pub struct WasmSsaBackend;
impl Backend for WasmSsaBackend {
    fn id(&self) -> &'static str {
        "ssa-wasm32"
    }
    fn output(&self) -> Output {
        Output::Wasm
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supports_program(&self, p: &Program) -> bool {
        crate::ssa_wasm::ssa_wasm_supported(p)
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        crate::ssa_wasm::SsaWasmBackend.compile_ssa(program)
    }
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
    /// Pick the first backend that can compile `p` for output `o`.
    pub fn select(&self, o: Output, p: &Program) -> Option<&dyn Backend> {
        self.list.iter().find(|b| b.output() == o && b.supports_program(p)).map(|b| &**b)
    }
    /// The default set: native SSA + wasm SSA.
    pub fn default_set() -> Self {
        let mut s = Self::new();
        s.register(alloc::boxed::Box::new(NativeSsaBackend));
        s.register(alloc::boxed::Box::new(WasmSsaBackend));
        s
    }
}
impl Default for Backends {
    fn default() -> Self {
        Self::default_set()
    }
}

/// Convenience: compile an SSA program to a given `Output` using the default set.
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
    fn sum_program() -> Program {
        // Build directly with the SSA builder (no locals-array/Mem ops) so both the native
        // and wasm backends accept it.
        use crate::ssa::{BinOp, FnBuilder, ProgramBuilder};
        let mut f = FnBuilder::new("main", &[]);
        let z = f.const_i64(0);
        f.print(z);
        let mut pb = ProgramBuilder::new();
        pb.add(f.finish());
        pb.build().unwrap()
    }

    #[test]
    fn default_set_has_both_backends() {
        let b = Backends::default_set();
        assert!(b.get("ssa-native-x86_64").is_some());
        assert!(b.get("ssa-wasm32").is_some());
        assert!(b.by_output(Output::Native).is_some());
        assert!(b.by_output(Output::Wasm).is_some());
    }

    #[test]
    fn compiles_to_native_elf_and_wasm() {
        let p = sum_program();
        let elf = compile_to(&p, Output::Native).expect("native");
        assert_eq!(&elf[0..4], b"\x7fELF");
        let wasm = compile_to(&p, Output::Wasm).expect("wasm");
        assert_eq!(&wasm[0..4], b"\0asm");
    }
}
