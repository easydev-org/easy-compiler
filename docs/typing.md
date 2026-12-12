# Faleth static type checking — `src/typecheck.rs`

The compiler now type-checks every program before codegen. This is the "M4" type
checker: a value+ref typed pass (the same `Ty` model as the backend, `no_std`)
that rejects ill-typed programs with clear messages:

| rejected | example |
|---|---|
| arithmetic on aggregates | `struct P{a:i64} let p:P; p * 2` |
| missing struct field | `p.zzz` |
| indexing a non-array | `let x=1; x[0]` |
| undefined variable / function | `return zzz;` / `nope()` |
| wrong arity | `g(1,2)` when `g(a)` |
| wrong argument type | passing a `P` to an `i64` param |
| wrong assignment / return type | `let b: bool = ...` mismatches |
| non-i64 / non-array misuse | switch subject, for bounds, indices |

Deliberate permissiveness (matches codegen, avoids false positives):
- `bool` and `i64` are both 8-byte words, so they coerce where the backend treats
  them identically (e.g. `r + (r<0)*16`).
- `T` and `ref T` are interchangeable at call boundaries (auto-ref).
- a raw `i64` address may initialize a `ref T` (pointer-as-array cast).

It reads each function's declared return type (the AST now keeps `ret_ty`), so
`return` is checked against it. Runs in `compile_source_for` right before the
escape checks (`borrow.rs`). 9 unit tests in `src/typecheck.rs`.
