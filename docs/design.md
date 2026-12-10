# easy-compiler design

Two of the three layers are language-independent and already verified:

1. **Backend** (`src/backend.rs`, cranelift no_std): consumes a tiny AST and
   emits x86-64 machine code. Independent of the concrete language.
2. **ELF writer** (`elf/`, `easy-elf`): wraps code into a loadable easyos ELF.
   Independent of the language and the backend.
3. **Frontend** (`src/frontend.rs`): THE language-specific part. Currently a
   placeholder subset; to be replaced once the easy language is specified.

Self-hosting path: every layer builds for `x86_64-unknown-none` with no std, so
`easyc` can run on easyos itself and emit easyos programs (L1). L2 (compiling the
compiler with itself) follows once the language is stable.
