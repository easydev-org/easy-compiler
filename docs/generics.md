# Faleth generics — monomorphization, and where async fits

## Generics: monomorphization (no erasure, no boxing)

Faleth takes the **Zig/Rust** approach: a generic type is a *template*, and every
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
the cost a systems language avoids. Since Faleth has value semantics and a fully
static type boundary (family charter §7), monomorphization is the natural fit and
keeps the family ABI byte-exact per instantiating type.

## Async — the honest status

Zig's historical `async` (removed in 0.11) transformed an `async fn` into a
**resumable state machine**: locals were packed into a frame (`@Frame`), each
`await` was a suspend point, and the user supplied the scheduler — the compiler
did *only* the state-machine + frame transform. Rust's `Future` is the same idea
with `Pin`+`Waker` and an executor.

Faleth can do the same **transform** — it is a frontend CPS/state-machine pass over
our existing control flow, with the frame allocated from an arena/`mmap` — but a
*usable* async needs an **executor + an I/O wakeup source**. We do not have an I/O
runtime yet. So, per the family charter §7:

- async is **expressible and typed in the IDL** now (methods can be `async`), so
  stubs and cross-language contracts can describe it;
- async **execution** in Faleth is deferred until there is an executor + capability
  I/O layer. We will not pretend `async fn` "works" before then.

This mirrors Zig's own conclusion: the transform is easy; the *memory model and
scheduling* are the hard part, so it is designed deliberately rather than rushed.

## Generic functions — call-site instantiation

`fn f<T>(x: T) -> T` is a template; each call site with a concrete argument type
produces a monomorphic instance (`twice(21)` -> `twice__i64`). Type arguments are
**inferred** from argument expressions (literals, variables with annotations,
address-of/binary results). Works across generic-calling-generic
(`fn apply<T>(a:T,b:T){ return pick(a,b); }`). Implemented in `mono::monomorphize_
functions` as an AST pass that: strips templates, scans all calls, unifies parameter
types against argument types to solve `T`, mangles, emits the concrete function, and
rewrites the call. Runs to a fixed point (instances may call other templates) and is
followed by a struct-mono pass (instances may name new generic structs).

Scope/limits: inference needs at least one inferable argument per type parameter;
**explicit** call-site type args (`pick<i64>(...)`) are not parsed yet (rely on
inference). Generic functions are not `export`ed as templates — an exported fn must
be monomorphic (boundary closure).

## Schema structs that Faleth can't hold as values — the marshalled boundary

A schema struct with `str` / `[T]` / `T?` / `Result` fields is a legitimate
**contract** type but is not representable in Faleth's value model. `inject_schema`
therefore treats it as **boundary-only**: it is *not* injected as a Faleth value
struct (you cannot `let u: User` in Faleth), but it stays in the schema `TypeEnv` and
crosses language boundaries by **marshalling** (`src/marshal.rs` + `src/stub.rs`),
exactly as `docs/modules.md`/`multi-runtime.md` describe.

Proven end-to-end (`main.rs::schema_str_struct_roundtrips_marshalled_boundary`): a
`struct User { id: u64, name: str, email: str? }` value is client-encoded,
server-decoded, replied, and decoded again over a `Transport` — including the
`Option` (`None`/`Some`) path. So:
- Faleth-representable schema structs → injected as values, linked directly;
- non-representable (str/list/optional/Result) schema structs → boundary-only,
  marshalled. Same IDL, two transports (charter §3/§7).
