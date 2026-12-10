//! # easy-compiler
//!
//! The compiler for the easyos ecosystem: it turns source of *the easy language*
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
pub mod schema;
pub mod interop;
pub mod marshal;
pub mod stub;
pub mod manifest;
pub mod callcheck;
pub mod mock;
pub mod frontend;
pub mod backend;

use alloc::string::String;
use alloc::vec::Vec;

/// Compile easy-language source to a loadable easyos ELF image.
pub fn compile_source(source: &str) -> Result<Vec<u8>, String> {
    let program = frontend::parse(source)?;
    let code = backend::compile(&program)?;
    Ok(easy_elf::build_elf(&code, program.entry_off, easy_elf::USER_BASE))
}
