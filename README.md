# easy-compiler

The **compiler for easyos**: turns source of *Flint* into a loadable
easyos ELF. Designed to be **self-hosting-capable** — the whole compiler builds
`no_std` for `x86_64-unknown-none`, so it can eventually run *on* easyos.

```
 source ──frontend──► AST ──backend──► cranelift IR ──► x86-64 code ──► easyos ELF
```

## Status (verified end-to-end)
- ✅ frontend (M1): variables, assignment, if/else, while, comparisons,
      arithmetic, and function calls
      (`fn main() -> i64 { <arithmetic> }`) — 4 unit tests.
- ✅ backend: cranelift (no_std, x86_64) lowers AST → machine code.
- ✅ `easy-elf`: minimal no_std ELF64 writer (ET_EXEC, PT_LOAD), matching
      easyos's loader — 2 unit tests.
- ✅ **proven**: `easyc examples/answer.fl` → ELF that executes and returns 42;
      `examples/arith.fl` (`1 + 2*3`) returns 7.

## Layout
```
src/frontend.rs   lexer + parser for Flint (placeholder subset)
src/backend.rs    AST -> cranelift IR -> machine code (no_std path)
src/main.rs       `easyc` driver (host binary: read file, write ELF)
elf/              `easy-elf` crate: no_std ELF64 writer for easyos
cranelift-nostd/  the vendored no_std patch set for cranelift (see its README)
vendor/           vendored cranelift + deps with the no_std patches applied
docs/             design notes
```

## Why no_std / vendored cranelift
To be **self-hosted on easyos** (an OS with no libc/std), the compiler must be
`no_std`. cranelift's core codegen is no_std-ready; a small patch set
(`cranelift-nostd/`) makes it build for `x86_64-unknown-none`. See
`cranelift-nostd/README.md`.

## Build & use
```
rustup target add x86_64-unknown-none
cargo build --bin easyc
./target/debug/easyc examples/answer.fl -o answer.elf
```
Host tests: `cargo test`.

## Roadmap (toward a usable, self-hosting compiler)
- [ ] define the real *Flint* language (syntax, types) — replaces `frontend.rs`
- [ ] variables, control flow (if/while/return), function calls
- [ ] multiple functions + symbol table + relocations in `easy-elf`
- [ ] no_std `cranelift-frontend` (or continue on the low-level dfg API)
- [ ] run the compiler *on easyos* (self-host L1), then bootstrap (L2)
