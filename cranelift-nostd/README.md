# Cranelift on no_std / x86_64-unknown-none — VERIFIED WORKING

Proven: `cranelift-codegen` 0.116 builds for `x86_64-unknown-none` (no libstd
linked) and generates correct x86-64 machine code from a `#![no_std]` crate.

## Proof
`fn() -> i64 { 42 }` compiled → bytes: 55 48 89 e5 b8 2a 00 00 00 48 89 ec 5d c3
(= push rbp; mov rbp,rsp; mov eax,42; mov rsp,rbp; pop rbp; ret).

## Repro
1. Cargo.toml deps: cranelift-codegen {default-features=false, features=["x86"]},
   target-lexicon {default-features=false}, libm.
2. `cargo vendor vendor`
3. `bash apply_nostd.sh`   (applies all patches to vendored sources)
4. `cargo build --target x86_64-unknown-none`

## The patches (apply_nostd.sh) — what no_std actually required
~10 small source patches, NOT a rewrite:
1. cranelift-control: default features [] (drop fuzz->arbitrary/std)
2. cranelift-codegen-shared: add #![no_std], replace env! with literal
3. regalloc2: default features [] (drop std)
4. cranelift-codegen Cargo: regalloc2/rustc-hash default-features=false, libm dep
5. bulk std:: -> core::/alloc:: across sources
6. collections: std::collections -> hashbrown (with an Fx-hasher default alias
   so bare HashMap::default() works without ahash/std)
7. rustc_hash::FxHashMap/FxHashSet (std-only aliases) -> crate::fx shim over hashbrown
8. std::sync::OnceLock -> crate::nostd_oncelock (single-threaded UnsafeCell)
9. timing.rs: thread_local -> OnceLock static; core::time::Duration; alloc::boxed
10. f32/f64 ceil/floor/trunc/round/sqrt -> libm
11. gate unwind (systemv/winx64/gimli) behind the `unwind` feature (not enabled)
12. generators (cranelift-isle, cranelift-codegen-meta) emit `core::`/`alloc::`
    instead of `std::` into generated code (PhantomData, slice::from_ref, Vec...)

## What it means
Cranelift's core codegen is genuinely no_std-ready; the gap is a handful of
dependency feature-defaults + generator output strings + float/OnceLock/unwind
shims. ~1 day of work, verified. This is the realistic backend for a compiler
that runs ON easyos (target x86_64-unknown-none), producing easyos programs.

## L1 bring-up COMPLETE: compiler-to-easyos-ELF pipeline works
- src/elf_writer.rs: minimal no_std ELF64 writer (ET_EXEC, one PT_LOAD R+X, entry
  at USER_BASE=0x8000000000) matching easyos's src/elf.rs loader (rejects
  PT_INTERP/PT_DYNAMIC). 2 host tests pass.
- compile_42_elf(): cranelift(no_std) -> machine code -> easyos ELF.
- Verified: `/tmp/easyos_prog.elf` readelf shows ELF64 EXEC x86-64, entry
  0x8000000000, LOAD R E; objdump shows correct `mov eax,42; ...; ret`.
This is the no_std cornerstone for a self-hosted (L1) compiler on easyos.
