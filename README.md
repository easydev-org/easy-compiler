# easy-lang-compiler

The **compiler and toolchain for the "easy" language family** — a family of
languages that **share one type IR, one module IR, one family ABI, and one cranelift
backend**, plus one shared runtime model (per-domain managed heaps). It targets
**easyos** (`no_std`, `x86_64-unknown-none`) and **Linux ELF**, and the compiler core
builds `no_std` so it can eventually run *on* easyos.

```
 source ──frontend──► AST / IR ──backend──► cranelift ──► x86-64 code ──► ELF
```

## The family (mineral theme)

| Language | Tier | Memory | Surface |
|---|---|---|---|
| **Flint** `.fl` | systems / AOT | **no GC** — manual + `defer`, arena | C/Rust-ish, structs, refs, arrays, `syscall` |
| **Basalt** `.bas` | embedded-managed / AOT | **GC compiled into the binary** (mark-sweep + free-list) | Go-like: `func`, `for`, goroutine `go` |
| **Opal** `.op` | embedded script VM | GC (shared domain heap) | Python-like, async/await, lists/dicts |
| (golike/kotlinlike/dartlike) | IR-tier demos | GC | tiny dialects over the shared int63 IR VM |
| **EarthVm** | external heavy VM | per-domain GC | hosts many frontends on one runtime |

See `docs/` for the charter, tiers, runtime design, and ABI.

## What works (verified end-to-end)

- **Flint**: frontend/typecheck/borrow-check, structs, generics (monomorphized),
  arrays `[T;N]` (bounds-checked), `defer`, `switch`, `for`, modules (`import`),
  `syscall`, atomics, fibers, real TCP + HTTP/1.1.
- **Basalt**: lowers to Flint + an in-binary managed runtime (`bs_vec_*`,
  `bs_str_*`, mark-sweep GC with size-class free-list, auto-GC root stack), and an
  IR-subset path onto the shared int63 JIT (`--basalt-jit`).
- **Opal**: bytecode VM, functions/recursion, `Result` (no exceptions), heap-backed
  lists/dicts/strings with container methods, async/await, cross-domain object
  messaging, runs as a Nodule domain.
- **Shared runtime (Nodule)**: per-domain managed `Heap` + pluggable GC
  (mark-sweep / refcount+cycle / moving), mailbox, dynamic arrays (`vec<T>`), UTF-8
  strings, GC stats. **One collector per heap.**
- **Whole-program JIT** with **int63 tagged values** (strings/vectors run native),
  reachable-function compilation, bounds-checked array indexing, div-by-zero safe.
- **EarthVm**: one heavy VM hosting golike/kotlinlike/dartlike **and Opal** on one
  shared runtime, each domain its own GC policy.
- **Shared standard library**: core algorithms written **once** (abs/min/max/gcd/pow/
  fib/clamp/sort/vec/string helpers) prepended to every IR dialect; Flint-tier value
  containers (`std/vec.fl`, `std/strvec.fl`, `std/hashmap.fl` fixed+growable,
  `std/strmap.fl` String→i64, `std/result.fl`); Basalt reuses the Flint map core via
  a thin façade.
- **Schema / boundary**: schema/DDL/proto → one Type IR, typed family ABI,
  marshal/stubs, JSON round-trip, conformance checks.

## Build & run

```
rustup target add x86_64-unknown-none           # for the no_std self-host check
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --offline --bin easyc
./target/debug/easyc --help                      # full CLI overview
```

Compile to native ELF (Linux):
```
./target/debug/easyc examples/answer.fl --target linux -o answer.elf      # Flint
./target/debug/easyc --basalt examples/sum.bas --target linux -o sum.elf  # Basalt
./target/debug/easyc examples/hashmap_std.fl --import std/hashmap.fl --target linux -o hm.elf
```

Run on the toolchain (AOT-first, interpreter fallback):
```
./target/debug/easyc --run golike      examples/fact.golike
./target/debug/easyc --basalt-jit      examples/basalt_jit.bas
./target/debug/easyc --opal            examples/fizz.op
./target/debug/easyc --earthvm-all        # 4 languages, one runtime
EASYC_GC_STATS=1 ./target/debug/easyc --opal examples/fizz.op   # heap counters
```

## Tests

```
cargo test --offline --lib                    # library (IR, runtime, JIT, Opal, EarthVm, ...)
cargo test --offline --bin easyc              # integration (compiles+runs real ELFs)
cargo build --offline --lib --target x86_64-unknown-none   # no_std self-host build
```

## Layout

```
src/frontend.rs   Flint lexer/parser
src/typecheck.rs  Flint type checker      src/borrow.rs   borrow checker
src/backend.rs    AST -> cranelift -> ELF (Flint/Basalt AOT)
src/ir.rs         shared IR + core stdlib + mini frontends + interpreter
src/jit.rs        cranelift JIT (int63 tagged values, services)
src/nodule.rs     embedded runtime services (domain heap/GC/mailbox, vec, str)
src/managed.rs    Heap + Gc policies (mark-sweep/refcount/moving)
src/basalt.rs     Basalt->Flint lowering + in-binary managed runtime
src/opal.rs       Opal bytecode VM (heap objects, async, cross-domain messaging)
src/earthvm.rs      external heavy VM (multi-language registry, JIT/AOT)
std/              Flint-written shared stdlib (vec/strvec/hashmap/strmap/result/...)
examples/         programs across the family
docs/             design, tiers, runtime, ABI, stdlib
vendor/           vendored cranelift + deps with the no_std patches applied
```

## Why no_std / vendored cranelift

To be **self-hosted on easyos** (no libc/std), the compiler must be `no_std`.
cranelift's core codegen is no_std-ready; a small patch set (`cranelift-nostd/`)
makes it build for `x86_64-unknown-none`. The **library** builds no_std; the `easyc`
CLI binary uses std (it's the host driver).
