//! Native code-generation backend: the shared IR lowered through **cranelift** to
//! machine code, wrapped as an ELF image.
//!
//! This is the production/native path. It deliberately does *not* contain any IR
//! translation of its own — it wraps [`crate::jit::compile_program`] (which lowers our
//! stack IR to cranelift's SSA form and emits x86-64 machine code) and then hands the
//! resulting blob to the ELF writer. Because the IR→cranelift translation is
//! target-ISA-independent, adding another native ISA is an `isa::lookup` change, not a
//! rewrite of this backend.

use crate::ir::{Instr, Program};
use crate::target::{Backend, Output, Tier};
use alloc::string::String;
use alloc::vec::Vec;

/// The cranelift-backed native backend.
pub struct CraneliftBackend;

/// The exact instruction subset `jit::compile_program` can lower. Mirrors `jit_ok`
/// (whole-program, service-capable). Anything outside this falls back to the
/// interpreter path.
fn native_supports(i: &Instr) -> bool {
    matches!(
        i,
        Instr::PushInt(_)
            | Instr::PushBool(_)
            | Instr::Add
            | Instr::Sub
            | Instr::Mul
            | Instr::Div
            | Instr::Mod
            | Instr::Eq
            | Instr::Ne
            | Instr::Lt
            | Instr::Gt
            | Instr::Le
            | Instr::Ge
            | Instr::Neg
            | Instr::And
            | Instr::Or
            | Instr::Not
            | Instr::Jmp(_)
            | Instr::Jz(_)
            | Instr::Halt
            | Instr::Return
            | Instr::Call(_, _)
            | Instr::Alloc(_, _)
            | Instr::Collect
            | Instr::HeapCount
            | Instr::Send(_)
            | Instr::Print
            | Instr::Stash(_)
            | Instr::Load(_)
            | Instr::LoadIdx(_, _)
            | Instr::StoreIdx(_, _)
            | Instr::Pop
            | Instr::VecNew
            | Instr::VecPush
            | Instr::VecLen
            | Instr::VecGet
            | Instr::VecSet
            | Instr::StrLit(_)
            | Instr::StrLen
            | Instr::StrCharCount
            | Instr::StrConcat
            | Instr::StrCmp
            | Instr::StrEq
    )
}

impl Backend for CraneliftBackend {
    fn id(&self) -> &'static str {
        "cranelift-x86_64"
    }

    fn output(&self) -> Output {
        Output::Native
    }

    fn tier(&self) -> Tier {
        Tier::Aot
    }

    fn supports(&self, instr: &Instr) -> bool {
        native_supports(instr)
    }

    fn supports_program(&self, p: &Program) -> bool {
        // Defer to the real whole-program check (reachable functions only).
        crate::jit::is_jittable_program(p)
    }

    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        let code = crate::jit::compile_program(program)?;
        Ok(easy_elf::build_for(easy_elf::Target::Easyos, &code, 0))
    }
}
