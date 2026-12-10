# Flint generics — monomorphization, and where async fits

## Generics: monomorphization (no erasure, no boxing)

Flint takes the **Zig/Rust** approach: a generic type is a *template*, and every
concrete use is compiled into its own instantiation.

```flint
struct Box<T> { v: T }
struct Pair<T> { a: T, b: T }

let x: Box<i64>;            // -> a concrete struct Box__i64 { v: i64 }
let p: Pair<Box<i64>>;      // -> Pair__Box__i64 { a: Box__i64, b: Box__i64 }
```

`src/mono.rs` runs as an AST pass **before** type-checking/codegen:

- generic struct declarations (`struct Page<T>`) are templates; they are **not**
  emitted themselves;
- each use with concrete type arguments (`Page<i64>`, nested `Page<Box<i64>>`)
  produces a fresh monomorphic struct with the type parameters substituted and
  its own exact layout;
- recursion is handled with a worklist to a fixed point (so `Pair<Box<i64>>` pulls
  in `Box__i64` transitively);
- names are mangled deterministically (`Page<i64>` → `Page__i64`,
  `Pair<Box<i64>>` → `Pair__Box__i64`).

Everything downstream (type checker, escape checker, backend) sees only ordinary
named structs, so monomorphization needs no changes there. Result: **zero-overhead
generics** — the code generated for `Box<i64>` is identical to a hand-written
`struct { v: i64 }`; there is no tag, no indirection, no box.

Scope today: **generic structs with explicit type arguments at use sites**.
Generic *functions* (`fn f<T>(x: T)`) need instantiation from call sites with
type inference, which is the next increment; they can already be written as
monomorphic helpers. (Verified: `examples/generics.fl` → 59.)

## Why not type erasure / boxing

Erasure (Java-style) needs a runtime tag + casts and boxes value types — exactly
the cost a systems language avoids. Since Flint has value semantics and a fully
static type boundary (family charter §7), monomorphization is the natural fit and
keeps the family ABI byte-exact per instantiating type.

## Async — the honest status

Zig's historical `async` (removed in 0.11) transformed an `async fn` into a
**resumable state machine**: locals were packed into a frame (`@Frame`), each
`await` was a suspend point, and the user supplied the scheduler — the compiler
did *only* the state-machine + frame transform. Rust's `Future` is the same idea
with `Pin`+`Waker` and an executor.

Flint can do the same **transform** — it is a frontend CPS/state-machine pass over
our existing control flow, with the frame allocated from an arena/`mmap` — but a
*usable* async needs an **executor + an I/O wakeup source**. We do not have an I/O
runtime yet. So, per the family charter §7:

- async is **expressible and typed in the IDL** now (methods can be `async`), so
  stubs and cross-language contracts can describe it;
- async **execution** in Flint is deferred until there is an executor + capability
  I/O layer. We will not pretend `async fn` "works" before then.

This mirrors Zig's own conclusion: the transform is easy; the *memory model and
scheduling* are the hard part, so it is designed deliberately rather than rushed.
