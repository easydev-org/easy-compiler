//! # easy-compiler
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
pub mod library;
pub mod ddl;
pub mod proto;
pub mod schema;
pub mod interop;
pub mod marshal;
pub mod stub;
pub mod manifest;
pub mod callcheck;
pub mod mock;
pub mod frontend;
pub mod borrow;
pub mod typecheck;
pub mod backend;

use alloc::string::String;
use alloc::vec::Vec;

/// Compile easy-language source to a loadable easyos ELF image.
pub fn compile_source(source: &str) -> Result<Vec<u8>, String> {
    compile_source_for(source, easy_elf::Target::Easyos)
}

/// Compile to an ELF for a specific target OS (easyos or Linux). Only the base
/// address and entry convention differ — the backend/ELF machinery is shared.
pub fn compile_source_for(source: &str, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    let program = frontend::parse(source)?;
    // static type check, then escape checks, before codegen.
    typecheck::check(&program)?;
    borrow::check(&program)?;
    let (code, entry_off) = backend::compile_with_entry(&program, target)?;
    Ok(easy_elf::build_for(target, &code, entry_off))
}
