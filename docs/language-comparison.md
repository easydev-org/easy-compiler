# The five core languages — what we transplant, drop, and add

This document is the design charter for the **five first-priority languages**:

| language | extension | lineage | role |
|---|---|---|---|
| **Faleth**   | `.faleth` | systems / C·Zig (no GC) | the systems tier + ABI endpoint; emits static ELF |
| **Kael**     | `.kael`   | Kotlin / Swift | null-safety `T?` + `Result`; the "no null/error bombs" application language |
| **Ruven**    | `.ruven`  | Rust / Nim | compile-time ownership / borrow checking |
| **Sylth**    | `.sylth`  | Swift | value semantics + ARC (refcount, `deinit`, `weak`) |
| **Gorn**     | `.gorn`   | Go | goroutine-style concurrency; runtime compiled into the binary |

Guiding principles (restated from `family-charter.md`):

1. **One paradigm per language.** Each language makes exactly one answer to memory, errors,
   concurrency and abstraction. We do **not** bolt a second paradigm onto a language "for convenience".
2. **Transplant the good idea, drop the historical baggage.** For every feature we ask: *does it
   carry its weight, or is it legacy debt we only keep because the original language couldn't break
   compatibility?* If it is debt, **we do not transplant it**.
3. **One backend, one ABI, one stdlib core.** All five lower to the canonical SSA IR, share the
   canonical ABI v1 (`abi-v1.md`) and the same linker/runtime; cross-language calls go through the
   typed boundary (`library-abi.md`, `stub.rs`), and multi-language programs run on **EarthVM**.
4. **No wheel reinvention.** Iteration, sorting, string algorithms, collections, Result helpers, GC,
   fibers, and the marshalling layer are written **once** and reused by all five.

Legend for every table below: **✔ transplant** (keep the good idea), **✘ drop** (historical baggage
we deliberately refuse), **➕ add/ours** (something the family invents or unifies beyond the original).

---

## 1. Faleth — systems tier (C / Zig lineage)

Declared profile: manual memory + `defer`, no GC, `ref T`, width-exact integers, `export fn` library
surface (the ABI's systems endpoint). This is the language *every other* language links against.

| feature | decision | notes |
|---|---|---|
| zero-cost native codegen, direct `call` | ✔ | one static ELF; shared cranelift backend |
| manual allocators / arena (`std/arena.fl`) | ✔ | explicit, no hidden allocation |
| `defer` (LIFO, runs on early return) | ✔ | replaces C's `goto cleanup`; deterministic |
| width-exact integers `i8..u64`, `usize` | ✔ | no integer-promotion footguns |
| `ref T` with **escape checking** | ✔ | refs to locals cannot escape (caught at compile time) |
| `export fn` typed library ABI | ✔ | the family's systems endpoint (`library-abi.md`) |
| **C preprocessor / macros** | ✘ | unsound, textual; not transplanted |
| **implicit integer promotions & UB** | ✘ | width-exact + defined behavior instead |
| **manual `malloc/free` pointer soup** | ✘ | `ref T` + allocators + escape checks, not raw pointers |
| **header/source split, ODR, link-order fragility** | ✘ | real modules (`--import`), one namespace |
| `syscall` returns `i64` errno (error-as-value) | ✔ | no exceptions in the systems tier |
| fibers + context switch (shared runtime) | ✔ | `Contexts`/`ctx_switch` shared with all |
| ➕ **emit real static ELF + `--emit-abi-version`** | ➕ | binary self-describes its ABI; no other systems lang does this by default |

Deliberately **not** here: classes, GC, ownership checking, exceptions — those are other languages.

---

## 2. Kael — null-safety + Result (Kotlin / Swift lineage)

Single focus: turn `null` and errors into values the **type checker forces you to handle**.

| feature | decision | notes |
|---|---|---|
| `T?` nullable + flow-narrowing (`if x != null`) | ✔ | Kotlin's best idea |
| `Result<T,E>` + `?` propagation | ✔ | the family's ONE error channel (no exceptions) |
| **non-local `return`/`break` from lambdas = error** | ✘ | Kotlin footgun; we require local control flow |
| **`!!` (assert-not-null) operator** | ✘ | the exact bomb we remove — no escape hatch |
| scope functions `let/also/takeIf/takeUnless` | ✔ | but with clear semantics, not 6 overlapping ones |
| data classes, sealed + exhaustive `when` | ✔ | checked exhaustiveness, no `else` fall-through |
| extension functions (type-directed dispatch) | ✔ | one canonical mangle (`__ext_<ty>_<name>`) |
| **implicit `it` in single-arg lambdas** | ✘ | ambiguous; require an explicit parameter name |
| **operator overloading via fixed names (`plus`, `invoke`…)** | ✘ | surprising; not transplanted |
| checked checked exceptions | ✘ | n/a — errors are `Result`, never thrown |
| **`companion object` as a second namespace** | ✘ | replaced by plain top-level `const`/`fun` (one place) |
| generics with multiple bounds | ✔ | `where T : A, B` |
| coroutines `async/await`, `yield` generators | ✔ | lowered to the SSA fiber/task model |
| collections: `map/filter/fold/groupBy/associateBy/chunked/windowed/…` | ✔ | eager, complete; `sortedBy` etc. are **builtins** (run on AOT/wasm) |
| ➕ prelude is **plain Kael source** (`import std/math/collections/strings`) | ➕ | users can read/extend the stdlib, not opaque builtins |
| ➕ `?` is the ONLY error propagation (no `throw`, no `try/catch` as the recommended path) | ➕ | one recommended form; `try{}/catch` exists only for `Result` unwrapping |

Drop rationale: Kotlin's `!!`, `it`, `companion object`, operator-overload names, and non-local
returns all exist for historical/ergonomic reasons and each has a safer or clearer replacement. We
keep the *ideas* (null safety, Result, data/sealed, extensions, coroutines) and drop the *escape
hatches*.

---

## 3. Ruven — ownership / borrow (Rust / Nim lineage)

Defining mechanism: a real **ownership checker** rejects the classic memory errors *before* codegen.

| feature | decision | notes |
|---|---|---|
| move semantics + `Copy` for scalars | ✔ | `str` owns; `i64/bool/&T` copy |
| borrow checking (`&T`, `&mut T`) | ✔ | conflicting mutable/shared borrows rejected |
| use-after-move / double-move / use-after-drop | ✔ (rejected) | compile-time, zero runtime cost |
| move-while-borrowed | ✔ (rejected) | soundness |
| lifetimes / borrow regions | ✔ (lexical to block end) | simple & sound; no annotation burden yet |
| **`unsafe` blocks** | ✘ | we do **not** transplant `unsafe` (interop goes through the typed ABI + a systems tier, not C-ABI UB) |
| **trait/impl coherence, blanket impls, specialization** | ✘ | Rust's trait system tax; not transplanted into a core language |
| **macro_rules! / procedural macros** | ✘ | compile-time build complexity; dropped |
| **`?` `From`-conversion error plumbing** | ✘ | errors are the family `Result` (Kael's model), not `From` chains |
| **async runtimes (tokio-style) / executors** | ✘ | concurrency is per-language (Gorn goroutines / Sylth tasks), not a trait ecosystem |
| lifetimes-prone reference-returning APIs | ✘ | discouraged; values + `ref` params only |
| ➕ ownership checks are **observable on AOT** | ➕ | accepted programs run as real ELF; violations fail *before* codegen (the Ruven AOT test suite) |
| ➕ one error model shared with Kael (`Result`) | ➕ | no `From`/`?`-conversion maze |

Rationale: Rust's *safety* is the transplant; Rust's *trait/macro ecosystem machinery* is the debt we
decline. Interop with the raw system layer is Faleth's job (typed ABI), so `unsafe` isn't needed.

---

## 4. Sylth — value semantics + ARC (Swift lineage)

Defining mechanism: reference types with a real refcount + value types with copy semantics.

| feature | decision | notes |
|---|---|---|
| `class` = refcounted reference, `deinit` on zero | ✔ | ARC, observable deinit |
| `struct` = value type, copied on assignment | ✔ | mutations don't alias |
| `weak` references (non-retaining, nil-able) | ✔ | dangling raw use rejected |
| statically-typed, no implicit numeric conversion | ✔ | predictable |
| **retain cycles solved by `unowned`/manual `weak` discipline only** | △ | we keep `weak`; a cycle collector is *not* promised for Sylth (Sylth is ARC, not GC) |
| **implicit `self` capture rules that surprise** | ✘ | explicit capture; no hidden `[weak self]` dance required |
| **protocol witness-table complexity / existentials** | ✘ | not transplanted (interfaces stay simple) |
| **`@objc`/runtime reflection** | ✘ | no Obj-C runtime baggage |
| optionals + `guard`-style early exit | ✔ | via the shared `T?` (same as Kael's null safety) |
| generics (monomorphized) | ✔ | per-language instantiation |
| ➕ deinit/ARC **observable on the AOT backend** | ➕ | struct copy independent, class `deinit` printed (the Sylth AOT test suite) |
| ➕ one `T?` semantics shared with Kael | ➕ | the family has a *single* optional model |

Rationale: Swift's value/ARC model is the transplant; its Objective-C-era runtime and protocol
machinery are debt. Cycles are the user's `weak` discipline (honest: ARC ≠ GC).

---

## 5. Gorn — concurrency + compiled-in runtime (Go lineage)

Defining mechanism: goroutine-style concurrency, and the runtime is **compiled into the binary**.

| feature | decision | notes |
|---|---|---|
| `go`-style lightweight concurrency (SpawnTask/Await, fibers) | ✔ | lowered to the shared task/fiber model |
| runtime compiled into the binary (one static image) | ✔ | literally holds: prelude + program = one ELF |
| simple `for`/`if`, no parentheses, fast compile | ✔ | ergonomic, low ceremony |
| multiple return values | ✔ | pairs / `Result` |
| **`panic`/`recover`** | ✘ | errors are `Result` (family rule); no panic/recover |
| **implicit `init()`, package-level global init order** | ✘ | not transplanted (init-order bugs) |
| **`interface{}`/`any` (untyped)** | ✘ | gradual typing stays *inside* a language; the boundary is statically typed |
| **`nil` on typed pointers everywhere** | ✘ | optionality is explicit (`T?`), not ambient `nil` |
| **GOPATH / lack of real modules** | ✘ | real modules (`--import`) |
| stdlib facades: string/number maps, Result | ✔ | written once over the shared `std/` |
| ➕ concurrency shares the **same fibers/runtime as all languages** | ➕ | not a per-language scheduler |
| ➕ same `Result`/`T?` as Kael & Sylth | ➕ | one optional/error model across the family |

Rationale: Go's *simplicity + goroutines + compiled-in runtime* are the transplant; `panic/recover`,
`interface{}`, implicit init, `nil`, and GOPATH are debt. Gorn reuses the family runtime instead of a
private one.

---

## 6. Cross-language interop & the EarthVM advantage

The five languages are **not five islands**. The family is built so they compose:

### 6.1 What is shared (avoid wheels)
| concern | one implementation | used by |
|---|---|---|
| **canonical data layout / ABI** | `src/abi.rs` (ABI v1, frozen; `abi-v1.md`) | all five |
| **IPC byte codec** | `src/marshal.rs` | all five (cross-process) |
| **typed boundary stubs** | `src/stub.rs` (schema interface → client/server) | all five |
| **shared Type IR (IDL)** | `src/types.rs`, `src/schema.rs` | all five (boundary types defined once) |
| **SSA IR + optimiser + cranelift → ELF** | `src/ssa.rs`, `src/ssa_native.rs` | Faleth, Ruven, Gorn (+ AOT for Sylth/Kael) |
| **SSA interpreter + GC policies + fibers** | `src/ssa.rs::Interp`, `src/nodule.rs` | all five (EarthVM domains) |
| **collections / string algorithms** | Kael prelude (`import collections/strings`) | all five (surface wrappers only) |
| **GC (mark-sweep / refcount+cycle / generational)** | `src/managed.rs`, `src/nodule.rs` | managed languages on one VM |
| **ELF writer / syscalls / fibers** | `elf/`, `std/syscall` path, `ctx_switch` | all five |
| **multi-language host** | `src/earthvm.rs` | a program may be built from several languages |

### 6.2 How they call each other
- **In-process, static link (zero marshalling):** a Faleth `export fn` is called by another language
  compiled into the same ELF via a direct `call`; complex objects cross as opaque **handles** (u64),
  errors as `Result`, strings as `(ptr,len)`. (`library-abi.md`, `abi-check*` guard drift.)
- **Cross-process / isolated domains:** a schema `interface` is turned into `stub.rs` client/server
  marshalling over a `Transport` (IPC). `easyc --gen-stubs` / `--gen-handlers` emit both sides.
- **EarthVM:** many language *domains* share one `Nodule` (one heap per policy, one scheduler),
  message-passing between domains (`SendMsgTo` / `RecvMsg`), supervision, and per-domain GC policy.
  This is the family's "operating system" advantage: the runtimes are *already* co-resident.

### 6.3 Why EarthVM makes us better than "just C ABI"
- **Shared GC + shared scheduler** across managed languages: a Kael value handed to a Sylth domain is
  moved/owned per the boundary, not copied through a `void*`.
- **Per-domain GC policy** (mark-sweep / refcount+cycle / generational) on one runtime — pick the
  right memory model per language without separate VMs.
- **Typed boundary with version + size handshakes** — no silent struct-drift across languages.
- **One standard library core** — collections/strings/Result written once, wrapped thinly per surface.

---

## 7. What the family adds beyond the originals (➕ summary)

| addition | why it matters |
|---|---|
| **A single frozen canonical ABI v1** across five languages + systems tier | no two languages disagree on a byte |
| **Typed library descriptor with `abi_version` + per-value `size_of` + drift check + runtime `abi_version()`** | safe evolution across versions/hosts |
| **Ownership pairing machine-checked** (`free_bytes` for buffers, `release_*` for handles) | no leaks by construction at the boundary |
| **Small-aggregate by-value + one SysV calling convention** | C-ABI-parity performance |
| **Result-only error channel + one optional model `T?`** family-wide | errors/absence never silently escape |
| **Shared fibers + EarthVM multi-domain scheduler** | real concurrency without per-language runtimes |
| **One stdlib core in plain source** (Kael prelude) | every language reuses; users can read it |
| **AOT observability of the "signature mechanisms"** (ownership rejects, struct value semantics, ARC deinit, actor/buffer) | the language's promise is proven on real ELF, not only in an interpreter |

---

## 8. What we deliberately do NOT do (anti-goals)

- **No second paradigm per language** (e.g. no GC in Faleth, no `unsafe` in Ruven, no traits/macros
  in a core language, no `panic`/`recover` in Gorn).
- **No deprecated/legacy spellings kept "for compatibility"** — one recommended form only; migration
  is bounded (`family-charter.md` §4).
- **No C-ABI `void*` boundaries** — the typed ABI is the contract; the systems tier (Faleth) is where
  raw system access lives.
- **No per-language re-implementation of stdlib/GC/scheduler** — those are shared.
- **No frozen probes as product surface** — the ten frozen languages are docs-only.

---

## 9. Status snapshot (honest)

- **ABI:** data layout frozen at v1.1 (iN/bool/f32/f64/str/[T]/?/Result/struct/enum/handle); version
  handshake (text + runtime), per-value `size_of`, drift check, ownership pairing, small-aggregate by
  value, real calling-convention test — all CI-green.
- **Five languages ABI-parity:** the same `add(i64,i64)->i64` is byte-identical across Faleth, Kael,
  Ruven, Sylth and Gorn (`tests/abi_cross_language.rs`).
- **Cross-language in one ELF:** a Ruven/Gorn/Sylth/Kael program calls a Faleth `export fn` by its
  plain (unprefixed) name and the single linked ELF runs it (`tests/interop_*`, `tests/cli_ext_dispatch.rs`).
- **EarthVM:** cross-domain `send`/`recv` works for all five; multi-domain concurrency with per-domain
  GC policy/stats and OTP-style supervision are tested (`tests/earthvm_core_*.rs`).
- **Strings + collections** are present in all five (see the matrix below), with `map/filter/fold` in
  all five and maps in four, and first-class functions/closures are in all five. The remaining gap is
  async/await outside Kael (Kael is furthest along); core data-structure/algorithm/function/generator
  surface is now aligned across the five.

---

## 10. Current core-language capability matrix (maturity snapshot)

This table records what is **implemented and tested** (interpreter + native AOT where applicable)
across the five first-class languages. It exists so "maturity" is measured, not asserted. Every row
is backed by a `tests/*` regression.

| capability | Faleth | Kael | Ruven | Sylth | Gorn |
|---|---|---|---|---|---|
| string literals + `len/upper/lower/trim/find/replace/split` | ✔ | ✔ | ✔ | ✔ | ✔ |
| list literal `[a,b,c]` + index + `len` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `sum/min/max/contains/indexOf/count/first/last` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `reversed/sorted/isEmpty` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `distinct/take/drop/zip/enumerate` | ✔ | ✔ | ✔ (`skip` aliases `drop`) | ✔ | ✔ |
| higher-order `map/filter/fold` (inline lambda) | ✔ | ✔ | ✔ | ✔ | ✔ |
| maps `{k:v}` + `get/insert/keys/values` | ✔ | ✔ | ✔ | ✔ | (dict via vec/dict builtins) |
| fixed arrays `[T; N]` | ✔ | — | — | — | — |
| closures / generators / async | — | ✔ | — | — | — |

Known IR-level limitations (documented, not hidden):
- **Gorn** now tracks *list-of-list* element types (zip/enumerate), so `z[0][1]` reads the inner
  element and list-producing methods support direct chaining; both are covered by
  `tests/gorn_nested_lists.rs`.
- **First-class functions/closures** (assign a lambda/function to a value, call it indirectly) now
  exist in all five languages (`tests/{ruven,sylth,gorn,faleth}_closures.rs`); capture-free only
  (consistent across languages), with `map/filter/fold` also inline.
- **Generators (`yield`)** are in all five languages (calling a generator collects its yields into a
  list; `tests/{ruven,sylth,gorn,faleth}_generators.rs`). **Async/await** remains Kael-only — the one
  remaining capability gap.

The **EarthVM** layer (shared `Nodule`, per-domain GC policy, cross-domain `send`/`recv` for all five,
multi-domain concurrency, and OTP-style supervision) is covered by
`tests/earthvm_core_matrix.rs`, `earthvm_core_concurrency.rs`, and `earthvm_supervision.rs`.
