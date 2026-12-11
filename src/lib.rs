//! # easy-lang-compiler
//!
//! The compiler for the easyos ecosystem: it turns source of *Flint*
//! into a loadable easyos ELF. Architecture (see docs/):
//!
//! ```text
//!   source  ──frontend──►  a tiny AST  ──backend──►  cranelift IR
//!                                                       │  (no_std cranelift-codegen)
//!                                                       ▼
//!                                              x86-64 machine code
//!                                                       │  (easy-elf, no_std)
//!                                                       ▼
//!                                              easyos ELF (ET_EXEC, PT_LOAD)
//! ```
//!
//! The frontend currently accepts a *placeholder* subset of the language:
//! functions returning an integer expression, so the whole pipeline
//! (parse → IR → codegen → ELF) is exercisable and testable end to end. As the
//! real language is specified, the frontend is replaced; the backend and ELF
//! writer are language-independent and stay.
#![no_std]
extern crate alloc;

pub mod types;
pub mod abi;
pub mod flint_ty;
pub mod module;
pub mod library;
pub mod ddl;
pub mod proto;
pub mod net_idl;
pub mod schema;
pub mod interop;
pub mod marshal;
pub mod json;
pub mod http;
pub mod netserver;
pub mod opal;
pub mod basalt;
pub mod stub;
pub mod manifest;
pub mod callcheck;
pub mod mock;
pub mod flint_str;
pub mod frontend;
pub mod mono;
pub mod boundary;
pub mod borrow;
pub mod version;
pub mod managed;
pub mod nodule;
pub mod caps;
pub mod ir;
pub mod plugin;
pub mod wasm;
pub mod earthvm;
pub mod jit;
pub mod conformance;
pub mod typecheck;
pub mod dialects;
pub mod jade;
pub mod graphite;
pub mod quartz;
pub mod diamond;
pub mod amber;
pub mod fluorite;
pub mod onyx;
pub mod tourmaline;
pub mod slate;
pub mod mica;
pub mod spinel;
pub mod obsidian;
pub mod backend;
pub mod target;
pub mod ssa;
pub mod ssa_wasm;
pub mod ssa_native;
pub mod stack_to_ssa;
pub mod flint_ssa;

use alloc::string::String;
use alloc::vec::Vec;

/// Compile easy-language source to a loadable easyos ELF image.
pub fn compile_source(source: &str) -> Result<Vec<u8>, String> {
    compile_source_for(source, easy_elf::Target::Easyos)
}

/// Compile to an ELF for a specific target OS (easyos or Linux). Only the base
/// address and entry convention differ — the backend/ELF machinery is shared.
pub fn compile_source_for(source: &str, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    let expanded = flint_str::expand(source)?;
    let mut program = frontend::parse(&expanded)?;
    mono::monomorphize(&mut program)?;
    // static type check, then escape checks, before codegen.
    typecheck::check(&program)?;
    borrow::check(&program)?;
    // Unified SSA pipeline first; fall back to backend.rs for programs still outside
    // flint_ssa's coverage (e.g. nested/cross-var array indexing).
    if let Ok(ssa) = flint_ssa::lower_ssa(source) {
        if let Ok(elf) = crate::ssa_native::compile_program_elf_for(&ssa, target) {
            return Ok(elf);
        }
    }
    let (code, entry_off) = backend::compile_with_entry(&program, target)?;
    Ok(easy_elf::build_for(target, &code, entry_off))
}

/// Compile with imported modules visible: `module.func(...)` calls link to the
/// module's native body in the SAME image (family module system). `sources` are
/// `(module_name, source)` for each imported module.
pub fn compile_source_with_modules(
    source: &str,
    sources: &[(String, String)],
    target: easy_elf::Target,
) -> Result<Vec<u8>, String> {
    let expanded = flint_str::expand(source)?;
    let mut program = frontend::parse(&expanded)?;
    let mut set = module::ModuleSet::default();
    for (name, src) in sources {
        let prog = frontend::parse(src)?;
        set.insert(module::ModuleIr::from_program(name, "flint", &prog));
    }
    mono::monomorphize(&mut program)?;
    typecheck::check_with_modules(&program, Some(&set))?;
    borrow::check(&program)?;
    // Prefer SSA for modules; fall back to backend.rs for Vec/String-heavy module programs.
    if let Ok(ssa) = flint_ssa::lower_ssa_with_modules(source, sources) {
        if let Ok(elf) = crate::ssa_native::compile_program_elf_for(&ssa, target) {
            return Ok(elf);
        }
    }
    let (code, entry_off) = backend::compile_with_modules(&program, Some(&set), target)?;
    Ok(easy_elf::build_for(target, &code, entry_off))
}

/// Compile with a schema IDL as the single source of truth for types: schema
/// structs are injected (no local duplication) and export boundaries are checked
/// to use only schema types. This is the "types defined once in the IDL" path.
pub fn compile_source_with_schema(
    source: &str,
    env: &types::TypeEnv,
    target: easy_elf::Target,
) -> Result<Vec<u8>, String> {
    let expanded = flint_str::expand(source)?;
    let mut program = frontend::parse(&expanded)?;
    boundary::inject_schema(&mut program, env)?;
    mono::monomorphize(&mut program)?;
    boundary::check_boundary(&program, env)?;
    typecheck::check(&program)?;
    borrow::check(&program)?;
    let (code, entry_off) = backend::compile_with_entry(&program, target)?;
    Ok(easy_elf::build_for(target, &code, entry_off))
}

/// Emit a module's neutral IR text (interface + metadata) for other family
/// languages to import. This is the cross-language surface.
pub fn module_ir_text(name: &str, source: &str, lang: &str) -> Result<String, String> {
    let prog = frontend::parse(source)?;
    Ok(module::ModuleIr::from_program(name, lang, &prog).render())
}

