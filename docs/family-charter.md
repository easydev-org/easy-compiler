# The easy language family — charter

This is the governing document for every language in the easy family (Faleth now;
Java-like / Kotlin-like / Scala-like and future ownership/ARC languages later).
It fixes *how many* ways there are to do a thing, *when* a new language is
justified, *what the backend may assume*, and *how versions evolve*. Every new
language and every release is measured against it.

It complements `docs/language-family.md` (architecture: shared Type IR, family
ABI, module IR, transport) — that doc says *how* languages interoperate; this one
says what each language is allowed to *be*.

--------------------------------------------------------------------------------
## 1. One paradigm per language

Each language has **exactly one** answer to each of these dimensions. Not "a
preferred style" — a single semantic model the compiler enforces.

| dimension        | each language picks exactly ONE |
|------------------|---------------------------------|
| memory / lifetime| manual + `defer` · RAII · ownership/borrow · ARC · region/arena |
| error handling   | error-as-value · exceptions · `Result` — one, not several |
| concurrency      | single-threaded · actor · async — one |
| abstraction      | `struct` **or** `class` (+methods), never both |

A language MUST NOT ship two answers to the same row (e.g. C++'s RAII *and* raw
manual pointers, or try/catch *and* error codes). This is the anti-C++/anti-Scala
rule: paradigms do not accumulate.

**Formatting is not a paradigm.** Identifier/indent/line-width "style" is not
promised by grammar; it is fixed by a single formatter shipped with the
toolchain (`easyfmt`): its output is the only accepted form. Do not claim "one
code style" — claim "one enforced set of invariants above", which is testable.

--------------------------------------------------------------------------------
## 2. When a new language is justified

> Open a new frontend only when a paradigm needs a **semantic guarantee that no
> existing language can express as a library** (lifetime / ownership / effect /
> type-system invariant). If it can be a library, it MUST be a library, not a
> language.

- Changing the memory model (a new row answer in §1) → new language. ✔
- Syntax sugar, API conventions, naming, formatting → library/tool, never a
  language. ✘

Rationale: N paradigms cost N toolchains, docs and onboarding. Spend that only
where library-level imitation is impossible.

--------------------------------------------------------------------------------
## 3. The backend MUST stay paradigm-neutral

"New paradigm = new frontend, shared core" only works if the shared backend
imposes **no** paradigm. The backend may provide only neutral primitives:

- values, pointers, calls, loads/stores (width-exact), control flow;
- a **scope-exit hook** the frontend can fill (Faleth lowers `defer` to it; RAII
  lowers destructors to it; others may leave it empty).

The backend MUST NOT bake in any one model: no automatic destructor insertion,
no built-in refcounting, no built-in borrow checking, no assumption that `ref T`
is non-owning or owning. All paradigm-specific behaviour lives in the frontend as
analysis + calls. Violating this leaks "each paradigm edits the backend" and
destroys the shared core.

--------------------------------------------------------------------------------
## 4. Versions, deprecation and migration

### 4.1 Surface version (per language)
- **minor**: strictly backward-compatible. May add features and mark things
  `@deprecated`. MUST NOT change or remove behaviour.
- **major**: removes deprecated items; afterwards only the single recommended
  form remains.

### 4.2 `@deprecated` is machine-readable, not a comment
Every deprecation carries structured metadata:

```
@deprecated(since = "9.3", removed_in = "10", replace = "Vec::new", migrate = "auto")
@deprecated(since = "9.4", removed_in = "10", replace = none)   // explicit hard removal
```

- A major that removes a deprecated item MUST ship **codemod support**
  (`easyc --migrate --from 9 --to 10`) that applies `replace`, plus a CI test
  that migrates the old corpus to the new version and still compiles. A hard
  removal without migration tooling is **not allowed** (cf. Python 2→3).
- Removal must be preceded by at least one **minor** deprecation window
  (deprecated in 9.x → removable in 10). No skipping the window.
- Removing a capability requires the capability to exist elsewhere (a better
  feature, or demoted to a library). Never "removed and just gone".

### 4.3 Family ABI / Module IR version independently
The **family ABI** and **Module IR** (`docs/modules.md`) have their **own**
version, separate from any surface version. They MUST stay stable across a
surface major and support limited multi-version coexistence. Otherwise a Faleth
v10 cannot import a v9 library, and Java-like↔Faleth interop is collateral damage
of a Faleth syntax change. Surface versions may break source; the ABI/IR may not
break cross-language compatibility.

### 4.4 Edition lock (bounded migration state)
A project pins one edition (`flint.edition = 9`); the compiler accepts only that
edition's rules — old spellings valid in 9, errors in 10. Migration may span at
most **one** prior edition (N-1) and is explicitly a **temporary** state, not a
permanent second paradigm. The recommended form is always exactly one (the
default edition).

--------------------------------------------------------------------------------
## 5. Faleth — declared profile (edition 1, pre-release)

Faleth is the first family language. Its fixed paradigm answers (per §1):

| dimension | Faleth's single answer |
|---|---|
| memory / lifetime | **manual memory + `defer`** (LIFO, runs on block exit and early return); explicit allocators; **no GC** |
| error handling    | **error-as-value** — no exceptions; `syscall` returns signed `i64` (`-errno`); failures are checked by the caller |
| concurrency       | **single-threaded** in-language today (OS processes / capability servers provide isolation and concurrency) |
| abstraction       | **`struct` only** — no classes, no inheritance; behaviour via free functions and `ref T` |

Additional fixed choices: value semantics + `ref T` with auto-deref/auto-ref;
compile-time **escape checks** (refs to locals cannot escape) + `defer` +
debug-hardened allocator (see `docs/memory-safety.md`); static **type checking**
(`docs/typing.md`); width-exact integers with `usize` pointers (`docs/integers.md`).

What Faleth deliberately does **not** have (and will not add as second paradigms):
ownership/borrow checking (that would be a *different* language per §2), ARC,
exceptions, classes. A future "ownership language" or "ARC language" is a new
frontend over the same core — not a Faleth feature.

Generation policy (per §4):
- Faleth is **edition 1**. Until a 1.0, surface breaking changes are allowed but
  still follow the deprecation + codemod discipline for anything already tagged
  `@deprecated`.
- The **family ABI** and **Module IR** are versioned separately and kept stable;
  Faleth surface changes must not break existing module/ABI consumers.

--------------------------------------------------------------------------------
## 6. Checklist for adding a family language

1. Choose exactly one answer per row in §1; write them in a section like §5.
2. Lower exported declarations to the **shared Module IR**; consume others' IR.
3. Emit the **family ABI** call (direct link if runtime-compatible, else via the
   marshalled/stub boundary).
4. Keep the backend untouched — implement all semantics as frontend analysis +
   calls over neutral primitives (§3).
5. Define its edition, deprecation metadata, and migration tooling (§4).
6. Prove cross-language interop with a test that links/runs against a module of
   another family language.

--------------------------------------------------------------------------------
## 7. The three family-wide invariants (enforced by the IDL)

Regardless of how much languages differ, the **schema/IDL** unifies three things
across every family language. `easyc --check-conformance <schema>` enforces them
(`src/conformance.rs`).

### 7.1 Generics + async are *expressible* (capability, not paradigm)
The IDL can declare parameterized types (`struct Page<T> { items: [T] }`) and
`async` methods (`async list(page: u64) -> Result<Page<User>, str>`). Each target
language implements them its own way — monomorphization vs erasure for generics;
`async/await` vs actor vs callback for async. **The IDL unifies what can be
*said*, not how it is *implemented*.** (Hard-wiring one async/generics model would
violate §1's one-paradigm rule.)

### 7.2 Errors are `Result<T, E>`, never `throw`
One cross-runtime error channel: `Result<Ok, Err>` (wire: `tag 0/1` + payload).
Exceptions require unwinding semantics that a GC runtime and a manual runtime
cannot align, so they are forbidden. A method that can fail returns `Result`;
returning a type named `*Error`/`*Exception` as the result is rejected as a
throw-style channel. **No exceptions, no `throw`, anywhere in the family.**

### 7.3 Strong types at the boundary (gradual typing stays *inside* a language)
The IDL/ABI layer is **fully, statically typed**. No `any`/`Any`/`dynamic`/
`Object` may cross the boundary (rejected). A language *may* be gradually typed
internally, but its boundary values are static schema types and a dynamic runtime
must validate them at the boundary (runtime tag check) — never pass an untyped
`any` across. This keeps "gradually typed language" from becoming "any escapes
the boundary".

These three hold **in addition to** §1 (one paradigm per language): each language
still picks one memory/error/concurrency/abstraction model; §7 only fixes the
*interop contract* they all share.

--------------------------------------------------------------------------------
## 8. Types have one home: the schema IDL (boundary closure)

The generic examples (`struct Box<T>` in Faleth) are **private implementation**
types, not boundary types. The rule that governs *boundary* types:

> A type that crosses a language boundary — appears in an `export fn` signature,
> an interface method, or a module interface — MUST be defined once in the schema
> IDL. Languages keep the ability to define **private implementation** structs,
> but those may not leak into a public boundary. Generic **templates** may live in
> the schema; their **instantiations** (`Box<i64>`) are produced per-language.

Three enforced rules (`src/boundary.rs`, and `easyc <file> --schema <idl>`):

1. **Injection (no duplication).** `easyc prog.fl --schema types.schema` injects
   the schema's structs into the program, so Faleth uses `Point` without a local
   `struct Point`. Redeclaring a schema type locally is an **error**
   ("remove the Faleth struct; let the schema own it").
2. **Boundary closure.** Every `export fn` parameter/return named type must resolve
   to a schema type; a private impl struct in an export signature is **rejected**
   ("boundary types must come from the schema IDL").
3. **Representability honesty.** A schema struct whose fields Faleth cannot lay out
   as a plain value (`str`, `[T]`, `T?`, `Result`) is rejected with a clear message
   rather than silently miscompiled — those need the marshalled boundary, not an
   in-image value.

This is *not* "delete the language's ability to define structs" — that would kill
private implementation types and contradict §2 (each paradigm is a frontend with
its own internals). It is "**the boundary type set is owned solely by the IDL**".

### Scope / next
- Today schema structs must be Faleth-representable (ints/bool/nested structs).
  `str`/list/optional/Result-typed schema structs map through the marshalled
  boundary (stub), not as in-image values; injecting them as values is future work.
- Generic *templates* in the schema + per-language instantiation is the intended
  continuation (Faleth already monomorphizes; the template just needs to be sourced
  from the IDL instead of the `.fl`).

### 8.1 The IDL describes values, never memory layout (no `ref` in schema)
`schema`/`DDL`/`proto` are **data-contract** IDLs: they say *what the data is*, not
*how a language lays it out in memory*. Therefore the IDL has **no `ref T` / no
pointers / no ownership**. `ref` is a language-internal construct (a specific
pointer model); putting it in the IDL would hard-wire one memory model into every
language and break GC/dynamic runtimes (a raw pointer handed to a GC runtime
dangles). The compiler **rejects** `ref` in a schema field with a clear message.

How to express links/recursion in data (the correct IDL idioms):
- `next: Node?` — a nullable value (logical link),
- `parent_id: u64` — an id/key,
- an **interface method** (`children(id) -> [Node]`) — behavior over relations.

Distinguish: a `ref T` on a **function parameter** (borrow/call convention) is fine
and is a language/impl detail; a `ref` in a **data field** is never a schema thing.

### 8.2 Generic templates live in the IDL; instantiation is per-language
`struct Box<T> { v: T }` can be declared in the schema as a **template**
(`TypeDef::Struct { params: [T], ... }`, fields referencing `Param("T")`). Faleth's
injector carries the params into the program and its **monomorphizer** produces the
concrete `Box__i64` etc. So the template is single-source-of-truth in the IDL while
the concrete instantiation remains a per-language (monomorphization vs erasure)
decision — consistent with §7.1 and §3.

--------------------------------------------------------------------------------
## 9. The ABI is frozen at v1 (canonical data layout)

The cross-language **data layout** — the byte size, alignment, and field offsets of every type — is
normative in **`docs/abi-v1.md`** and pinned by **`tests/abi_v1.rs`**. It is **frozen**: any change
that alters a byte there requires a v2 and a migration story; adding a *new* type (e.g. floats,
handles) is additive and does not change existing bytes.

Two layers, versioned independently (per §4.3):
- **Data layout** (frozen v1): `iN/bool/str(ptr,len)/[T](ptr,len)/T?/Result/struct/enum`. Every
  language lowers its high-level features onto these bytes; it never invents new ABI concepts.
- **Machine contract** (evolving): calling convention (SysV-style, structs by pointer, 16-aligned),
  symbol/version handshake, error-as-value, caller-owned buffers + paired `free_bytes`. Documented in
  `docs/abi-v1.md §5`; floats/handles/`abi_version()`/callback ABI are explicit v1 gaps (§6).

Rule of thumb: if a new language feature seems to need a new ABI concept, give it an `u64` **handle**
and boundary functions — do not grow the layout.
