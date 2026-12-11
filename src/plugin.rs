//! Language plugin contract — the seam that turns every family language into a
//! **self-contained, separately-maintainable unit** that the core (easyc / Geode) drives.
//!
//! Design: the *core* keeps only the foundation that other languages lower/compile onto:
//! the shared IR (`ir::Instr`), the backend/ELF writer, the `Nodule` runtime (per-domain
//! heap + GC policy + `caps` interop) and the type ABI (`types`/`marshal`/`boundary`).
//! Everything else — each language's parser, checker, lowering strategy, and runtime
//! profile — is a [`Language`]. This module defines that trait and the value types a
//! language declares, so a language can be registered (and, later, dynamically loaded)
//! without touching the core.
//!
//! The trait is deliberately object-safe (`Box<dyn Language>`) so it can be backed by an
//! in-tree Rust module today and by a `cdylib`/WASM plugin behind a C-ABI vtable later.

use crate::ir::Program;
use crate::managed::GcPolicy;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// A structured language error (no panics across the plugin boundary).
#[derive(Clone, Debug, PartialEq)]
pub struct LangError { pub phase: Phase, pub message: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase { Parse, TypeCheck, Ownership, Lower, Runtime }

impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = match self.phase { Phase::Parse => "parse", Phase::TypeCheck => "type", Phase::Ownership => "ownership", Phase::Lower => "lower", Phase::Runtime => "runtime" };
        write!(f, "{} error: {}", p, self.message)
    }
}
impl LangError {
    pub fn new(phase: Phase, msg: impl Into<String>) -> Self { LangError { phase, message: msg.into() } }
}

/// How a language maps its execution onto the shared runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeSpec {
    /// default per-domain GC policy for this language
    pub gc: GcPolicy,
    /// how the language is compiled/executed
    pub kind: ExecKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecKind {
    /// lowers to the shared IR and runs on the IR interpreter / JIT
    SharedIr,
    /// compiles to a native ELF via the shared backend (systems languages)
    NativeAot,
    /// has a bespoke typed evaluator with semantics the IR can't express yet
    /// (effects, HM, STM, actors …); still returns IR-compatible results for interop
    TypedEvaluator,
}

/// A language plugin: the five pieces (front-end, checker, lowering, runtime, caps)
/// behind one object. `check` + `lower` are the essential pair; `run_typed` is for
/// languages that (for now) execute on a bespoke evaluator rather than the shared IR.
pub trait Language {
    /// canonical name used by the registry / CLI (`"jade"`).
    fn name(&self) -> &'static str;
    /// file extension without the dot (`"jad"`).
    fn ext(&self) -> &'static str;
    /// the runtime profile (GC policy + execution kind).
    fn runtime(&self) -> RuntimeSpec;

    /// Static checks (types/ownership/effects…). MUST reject invalid programs.
    fn check(&self, src: &str) -> Result<(), LangError>;

    /// Lower to the shared IR (`ir::Program`). Languages on the typed-evaluator path
    /// may additionally lower a supported subset; return `Err` when they don't.
    fn lower(&self, src: &str) -> Result<Program, LangError>;

    /// Run on the language's typed evaluator (used by the dedicated CLI/tests). Returns
    /// the program's printed output. Default: not supported on the shared-IR path.
    fn run_typed(&self, _src: &str) -> Result<Vec<String>, LangError> {
        Err(LangError::new(Phase::Runtime, "this language has no typed evaluator; run via shared IR"))
    }

    /// Compile to a native ELF (only [`ExecKind::NativeAot`] languages). Default: unsupported.
    fn compile_aot(&self, _src: &str, _target: easy_elf::Target) -> Result<Vec<u8>, LangError> {
        Err(LangError::new(Phase::Lower, "this language has no AOT path"))
    }

    /// Can this whole program go native via the shared JIT? (cheap default: no)
    fn is_jittable(&self, _src: &str) -> bool { false }
}

/// The registered language plugins, owned by the host (Geode / CLI). Replaces the old
/// `BTreeMap<String, fn>` with a map of boxed trait objects, so a plugin can carry state.
pub struct Registry {
    langs: alloc::collections::BTreeMap<String, alloc::boxed::Box<dyn Language>>,
}

impl Registry {
    pub fn new() -> Self { Registry { langs: alloc::collections::BTreeMap::new() } }
    pub fn add(&mut self, lang: alloc::boxed::Box<dyn Language>) {
        self.langs.insert(String::from(lang.name()), lang);
    }
    pub fn get(&self, name: &str) -> Option<&dyn Language> { self.langs.get(name).map(|b| &**b) }
    pub fn names(&self) -> Vec<String> { self.langs.keys().cloned().collect() }
    pub fn count(&self) -> usize { self.langs.len() }
}
impl Default for Registry { fn default() -> Self { Self::new() } }

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::string::ToString;
    use super::*;

    #[test]
    fn registry_drives_language_plugins() {
        // A registry of `Box<dyn Language>` — Jade and Graphite register as self-contained
        // plugins, and the core drives them purely through the trait (no knowledge of their
        // internals): name/ext/runtime profile, check, run.
        let mut reg = Registry::new();
        reg.add(crate::jade::plugin());
        reg.add(crate::graphite::plugin());
        assert!(reg.count() >= 2);

        // Jade: typed checks reject ill-typed; valid program runs through run_typed.
        let jade = reg.get("jade").expect("jade registered");
        assert_eq!(jade.ext(), "jad");
        assert!(jade.check("fun main() { val x: i64 = 1 + true\nprint(x) }").is_err(), "jade rejects int+bool");
        assert_eq!(jade.run_typed("fun main() { val x: i64 = 6 * 7\nprint(x) }").unwrap(), vec!["42".to_string()]);

        // Graphite: ownership checks reject use-after-move; AOT path produces a native ELF.
        let g = reg.get("graphite").expect("graphite registered");
        assert_eq!(g.runtime().kind, ExecKind::NativeAot);
        assert!(g.check("fn main() -> i64 { let a: str = \"hi\"; let b: str = a; print(a); return 0; }").is_err(), "graphite rejects use-after-move");
        let elf = g.compile_aot("fn main() -> i64 { let x: i64 = 20; let y: i64 = 22; print(x + y); }", easy_elf::Target::Linux).unwrap();
        assert_eq!(&elf[0..4], b"\x7fELF", "graphite compiles to native ELF via the plugin ABI");
    }
}
