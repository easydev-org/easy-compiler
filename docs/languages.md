# The easy language family — mineral names

The family is named after **minerals**, with a built-in narrative: raw stone →
polished gem maps to low-level → high-level, and manual memory → runtime → GC.

| language | gem | tier | memory / execution | status |
|---|---|---|---|---|
| **Flint** `.fl` | flint (燧石) | systems core | manual + `defer`, no GC | implemented (the shared core) |
| **Basalt** `.bas` | basalt (玄武岩) | Go-like | runtime **compiled into** the binary | v0 (this doc) |
| **Obsidian** `.obs` | obsidian | Rust-like ownership | reserved | planned |
| **Marble** `.mrb` | marble | Java-like OO | reserved | planned |
| **Jade** `.jd` | jade | Kotlin/Scala-like | reserved | planned |
| **Opal** `.op` | opal (欧泊) | Python-like | **shared IR** (lowers to `ir::Instr`) | v0 (this doc) |
| **Amber** `.amb` | amber | Swift-like ARC | reserved | planned |
| **Quartz** `.qz` | quartz | pure/dataflow | reserved | planned |

All still share one Type IR / marshal / module IR / family ABI / cranelift backend.
Each is a **frontend**; the backend and interop machinery are common. "Mineral" is
the theme; the tiers are the family's one-paradigm-per-language rule
(`docs/family-charter.md` §1).

## Basalt — Go-like, runtime compiled into the binary (`src/basalt.rs`)

Basalt is a distinct Go-flavored **frontend** that lowers to Flint + a **runtime
prelude**, then compiles with the SAME backend and ELF writer. "The runtime is
compiled into the binary" is literal: the prelude (arena allocator over `mmap`,
atomic-backed helpers) and the user program become one static image — no
interpreter, no dynamic runtime to load.

```basalt
func add(a: i64, b: i64) -> i64 { return a + b }
func main() -> i64 {
  var s = 0
  for i := 0; i < 5; i = i + 1 { s = s + add(i * i, 0) }   // C-style for
  return s   // 30
}
```
Lowering (token-level): `func`→`fn`, `var x =`→`let x =`, `x := E`→`let x = E`,
C-style `for init; cond; post {}` → `init; while cond { body post }`. Build:
`easyc --basalt prog.bas -o prog --target linux`; inspect with
`easyc --basalt-flint prog.bas`. `examples/sum.bas` → 30.

Why transpile-to-Flint: it proves the "one shared backend, many frontends" promise.
Basalt is a real frontend; its codegen is shared. A future Basalt can grow its own
lowering (real goroutines/GC) without touching cranelift.

## Opal — Python-like, bytecode VM (`src/opal.rs`)

Opal is the dynamic, interpreted tier: **source → bytecode → stack VM**. No machine
code, no cranelift — a real interpreter, which is what a Python-like runtime is.

```opal
let s = 0
let i = 1
while i <= 5 { s = s + i  i = i + 1 }
print(s)   # 15
```
Bytecode (`--opal-bc`): `Push/Load/Store/Add/…/Jz/Jmp/Print/Halt`, a value stack +
locals slot array. `if/elif/else`, `while`, ints, arithmetic/comparison, `print`,
comments. Run: `easyc --opal prog.op`; disassemble: `easyc --opal-bc prog.op`.
`examples/fizz.op` → 120. (Brace/Newline surface rather than significant
indentation in v0; Python-like *semantics*, simpler lexer.)

**Dynamic object model (v0.1).** Values are dynamic and reference-typed:
`Int · Bool · Str · List · Dict`. Lists and dicts are heap objects shared by
**reference** (`b = a` aliases; `b[0] = 9` mutates `a` too, exactly like Python),
implemented with `Rc<RefCell<..>>` — deterministic refcount GC (no tracing
collector). Supported: string/list/dict literals, indexing + index-assignment,
`+` concatenates strings/lists, deep `==`, builtins `len/str/int`, `print` of any
value. Example `examples/wordfreq.op` counts words in a list into a dict and
demonstrates list aliasing.

## Network proto IDL (`src/net_idl.rs`)

The family's network service description: `message`/`enum` lower to the SHARED
`Type` IR; `service` methods carry an **RPC shape** and are fallible by default
(Result-not-throw at the wire too):

```proto
message User { id: u64 = 1, name: str = 2, email: str? = 3 }
service UserService {
  get(id: u64) -> User                 // unary
  watch(id: u64) -> stream User        // server-stream
  upload(stream User) -> u64           // client-stream
  chat(stream User) -> stream User     // bidi
}
```
All four `RpcKind`s are recognized; messages/replies travel over the existing
`stub`/`marshal`/`json` boundary (binary or JSON wire). So a Basalt server and any
other family client speak one schema across the network.

## Opal — functions + async/await (Python-asyncio model)

Opal gained **user functions** and a **cooperative async scheduler** — the
Python-like concurrency model (single-threaded event loop, `asyncio`-style):

```opal
async fn greet(tag) {
  print(tag + " start")
  print(tag + " end")
}
let h1 = spawn(greet("A"))   # schedule a task
let h2 = spawn(greet("B"))
await h1                      # run the loop until h1 completes
await h2
```

Semantics:
- `fn`/`async fn` — user functions; recursion works (`fact(n)`).
- `spawn(f(args))` — create a **task** (a coroutine with its own frame stack),
  returns a handle.
- `await h` — if task `h` is done, take its result; otherwise **suspend** the
  current task and let the event loop run others until `h` completes, then resume.
- Single-threaded, cooperative, refcount values. Blocking work (net) goes through
  the `Host`, so the VM itself never blocks on syscalls.

Implementation: `src/opal.rs` — a frame-per-function call stack, a task table with
`Ready/Waiting/Done` states, and a round-robin event loop (`run_program`). Each
instruction slice advances one inner frame; `Await` sets `Waiting(target)` and
returns to the loop, which resolves waiters when their target becomes `Done`.
Verified: `async_spawn_await_basic` (order 0,1,2,3), `async_two_tasks_interleave`,
and a real net fetch runs as a spawned task while `main` awaits it.

**Why async in Opal, not Flint/Basalt:** async is a *frontend paradigm choice*
(charter §1). Opal, being the high-level dynamic tier (Python analog), adopts the
async/await model; the systems tier (Flint) stays synchronous and the Go-like tier
(Basalt) uses fibers. All three still share the lower primitives and the schema/
transport boundary.

## Opal — Result errors + real concurrent I/O

Two things the family requires of every language, applied to Opal:

**1. Result, never exceptions (family rule, §7.2).** Opal has **no `try/raise`**.
Fallible operations return a `Result` **value**: `Val::Result { ok, val }`. Net
builtins return Results and the language exposes `is_ok(x)` / `is_err(x)` /
`unwrap(x)` / `unwrap_err(x)`:

```opal
let c = net_connect(port)
if is_err(c) { print("connect failed")  return 0 }
let fd = unwrap(c)
```

**2. Real concurrent (cooperative) I/O.** `net_try_recv(fd)` is **non-blocking**:
`Ok(line)` if a full line is ready, else `Err("WouldBlock")`. A task loops
`yield()` until data is ready, so multiple in-flight requests interleave:

```opal
async fn fetch(tag) {
  let fd = unwrap(net_connect(port))
  net_send(fd, tag)
  let got = 0
  while got == 0 {
    let r = net_try_recv(fd)
    if is_ok(r) { print(tag + "=" + unwrap(r))  got = 1 } else { yield() }
  }
}
spawn(fetch("aa"))  spawn(fetch("bb"))
```

Verified against a server that sleeps 0.4 s per request: **two fetches finish in
~408 ms, not ~800 ms** — genuine concurrency, not serialized. `yield()` re-queues
the task; the scheduler is round-robin (`run_program` picks the next ready task
after the current one). `examples/interop/async_concurrent.op` +
`slow_server.py`.

So Opal is the async tier with Result errors: single-threaded cooperative I/O, no
exceptions. Flint stays sync (defer), Basalt uses fibers — each its own paradigm,
all sharing Result-not-throw and the schema/transport boundary.

## GC — reference counting + cycle collector (CPython model)

Opal now matches **CPython's** memory model, not a tracing GC:

- **Reference counting** (`Rc<RefCell<..>>`): containers are freed **immediately**
  when the last reference drops — same "destroy on zero refcount" semantics CPython
  has. This is why `del`-style immediate release works.
- **Cycle collector** (`GcSpace`, CPython's `gc`): pure refcounting can't reclaim a
  cycle (`a` referencing `a`). All containers are tracked by **weak refs** (so being
  tracked never keeps them alive); periodically the collector **marks** every
  container reachable from the roots (all task value stacks) and **clears the
  contents** of tracked containers that are unreachable — breaking the cycle so
  their internal refcounts fall to zero and plain `Rc` frees them.
  Collection runs when allocations exceed a threshold and when a task completes.

So: ordinary objects → refcount immediate free (CPython-like); cycles → collector
reclaims (CPython's gc). Not a stop-the-world tracing GC (that would lose the
immediate-release semantics and diverge from Python).

Verified: `cycle_collector_reclaims_unreachable_cycle` (a self-referential list that
would leak is freed after collect), `no_false_collect_of_reachable` (a rooted
container is untouched), `vm_collect_reclaims_cycle_not_in_roots` (VM-level).

Honest limits: single-generation (not CPython's 3 generations yet — a perf
optimization, not correctness), and the root set is the task stacks (Opal has no
globals). A generational split is a later optimization.

### Reuse across languages

The GC is **not** reusable the way atomics are. GC is a **memory-model paradigm**
(charter §1), so:
- it is reusable **only** by a language that (a) adopts the *same* refcount+cycle
  model AND (b) shares the *same* runtime object layout / root-scanning protocol;
- a future **Dart-like or Kotlin/JVM-like** language uses a **generational tracing
  GC** with its own object model and scheduler roots — it does **not** reuse this
  collector; it would implement its own (or share a runtime layer first).
So reuse requires "same memory model + shared runtime object ABI", which is a
stronger requirement than the backend-neutral atomics/fibers primitives.

## Classification & runtime convergence (four orthogonal axes)

A language is not "one of three kinds" — it is a point on **four orthogonal axes**.
This avoids class drift (same language, different implementation) and tells us how
many runtimes we actually need to build.

### The four axes

1. **Memory / GC** — manual(no GC) · reference-counting · tracing · none. *Decides
   whether two languages can share one heap natively.*
2. **Runtime placement** — no-runtime · statically-embedded · external VM.
   *Decides deployment shape.*
3. **Execution engine** — pure-interp · baseline-JIT · optimizing-JIT · AOT.
   *Decides cold/warm perf; does NOT change semantics or interop.*
   (Note: CPython is pure-interp, but PyPy is a tracing JIT; V8 tiers
   interp+Sparkplug+TurboFan; JVM/CLR are *tiered* JIT; BEAM is closer to
   baseline. "interp vs JIT" is a spectrum, not two buckets.)
4. **Concurrency model** — single-thread · M:N · isolate/actor · async.

### Runtime convergence — we build a FEW runtimes, not one per language

| runtime | covers | notes |
|---|---|---|
| **R1** native AOT backend (no managed heap) | Flint + future rust/cpp/carbon-like | shared cranelift backend, no GC |
| **R2** one general embedded managed runtime | Go-like, Swift-like(ARC), Dart-like | param'd GC + scheduler; **one process = one config** |
| **R3** one multi-domain heavy VM | JVM-like + CLR-like + Kotlin/Scala-like **and** BEAM-like **and** Dart-like | see docs/vm-multidomain.md |
| **R4** per-language light interpreters | Python/PHP/Ruby-like | **not merged** |
| **D** pure-data / contract (no runtime) | schema / proto / DDL | parser + codec only |

- **R2** = one embedded runtime **parameterized by GC policy + scheduler** (charter:
  one active config per process; `src/managed.rs` proves pluggable GC). Language
  differences live in the frontend + chosen policy, not in three binaries.
- **R3** = ONE heavy VM, **domain-first**: a domain = heap + GC + scheduler + error
  boundary. JVM/CLR/Kotlin/Scala = one big shared domain; BEAM = many small isolated
  domains (per-domain GC + message passing + reduction preemption + supervision);
  Dart-like = isolates. Dart already ships exactly this (isolate = independent heap).
  **Do NOT build jvmlike and clrlike separately — they are siblings.** Build R3
  domain-first, or BEAM cannot fit.
- **R4**: pure interpreters are cheap and divergent; each language gets its own
  (no forced unification). Opal today is an *embedded* VM (`easyc --opal`), a
  pragmatic variant, not an external-VM deployment.
- **BEAM does fit R3** — via the multi-domain architecture, NOT a shared-heap JVM.
  See docs/vm-multidomain.md for the full argument.

## Memory model by tier (correcting a common confusion)

The family has **four memory tiers**; do not conflate them:

| Tier | Languages | GC? | Runtime |
|---|---|---|---|
| **Systems / no-GC** | **Flint** | **No** — manual + `defer`, bump arena (`std/arena.fl`) | none (bare metal / OS syscalls) |
| **Embedded-managed** | **Basalt** | **Yes** — GC compiled INTO the binary | Nodule-style heap+GC statically linked |
| **Embedded script VM** | Opal | Yes | Nodule domain, bytecode VM |
| **External heavy VM** | EarthVm-hosted frontends | Yes | EarthVm (JIT/AOT), shared per-domain heap |

**Basalt is NOT no-GC.** "runtime compiled into the binary" *means* it carries a GC —
just linked in (like `dart compile exe`), not loaded from a library. Only **Flint** is
the no-GC/manual tier. So there are two container implementations on purpose:
- `std/vec.fl` — the **Flint (no-GC)** value Vec: mmap + manual `vec_destroy`.
- `src/basalt.rs` `MANAGED_RT` — the **Basalt (managed)** Vec: `bs_vec_*` on the GC
  heap, with a mark-sweep collector (`bs_collect_roots`) linked into the image.
Same algorithm, one per tier — "write once per tier", matching each tier's memory model.

## Opal container methods

Opal now parses postfix method calls on expressions: `xs.append(v)`, `xs.pop()`,
`xs.contains(v)`, `d.keys()`, `d.values()`, `d.get(k)`. `append`/`contains` are 2-arg
(via Call2: receiver + value); `keys`/`values` build new heap lists; `get` is index.
These operate on the same heap-backed lists/dicts as indexing, so mutation/aliasing
semantics are consistent. `examples/wordfreq.op` and method tests pass.

## Opal `for` loops

Opal gains `for VAR in range(n) { ... }`, `for VAR in range(a, b) { ... }`, and
`for VAR in <list> { ... }`, desugared in the compiler to the while/IndexGet/Inc
pattern (no new VM instructions). `range(x)` is recognised as a loop source, not a
function. Verified: range(3) -> 0,1,2; range(1,4) -> 1,2,3; list iteration sums.

## Opal break / continue

`break` and `continue` work in `while` and `for`. The compiler keeps a loop-context
stack (break-jump and continue-jump patch lists, plus the continue target): `break`
patches to the loop end, `continue` to the head (while) or the increment (for). Verified
in while, range-for, and list-for.

## Opal boolean operators

`and`, `or`, `not` are supported. Precedence: `or` < `and` < comparison < arithmetic;
`not` is a prefix unary operator. `and`/`or` **short-circuit** and return an operand (Python semantics): `a or b` evaluates
`a`; if truthy the result is `a` (b not evaluated), else the result is `b`. `a and b`
evaluates `a`; if falsey the result is `a` (b not evaluated), else `b`. Implemented with
`JzKeep`/`JnzKeep` (peek-and-jump, keeping the operand) so `0 or 42 == 42`, `7 and 9 == 9`,
and the right side is skipped when short-circuited.

## Opal dict.get(key, default)

`d.get(k)` indexes (raises if missing, like `d[k]`); `d.get(k, default)` returns the
value if present else `default` (new `Instr::DictGet`, pops key+default+dict). Works on
dicts; 1-arg `.get` also works on lists.

## Opal loop-else (Python semantics)

`while cond { ... } else { ... }` and `for x in ... { ... } else { ... }` run the `else`
block only when the loop finishes by its normal termination test — **not** when it exits
via `break`. `continue` does not suppress `else`. Codegen: the loop's condition-false jump
targets the else block; `break` jumps past it to the loop end. Test `loop_else` covers
while/for-range/for-list, break-skips-else, and continue-keeps-else.

## Basalt `for` with break/continue and nesting

Basalt `for init; cond; post { body }` desugars to `while cond { body; post }`. Two fixes:
- `continue` inside the loop's own body is rewritten to `post; continue`, so the increment
  still runs (otherwise the while-loop spins forever).
- The body is recursively lowered, so **nested `for`** loops and `:=` inside the body are
  handled (previously copied verbatim and mis-compiled). `break` already worked.
Verified: `for ... { if i==2 continue; if i==5 break; s+=i }` -> 8; nested `for` 3x2 -> 6.

## Opal f-strings

`f"..."` / `f'...'` interpolate `{expr}` holes: each hole is parsed as a full Opal
expression and inserted via `str(expr)`; the f-string lowers to string concatenation
(starting from an empty string, so it is always a `str`). `{{` and `}}` are literal
braces. The lexer is brace-depth-aware, so quotes/brackets inside a hole (e.g.
`f"{d["k"]}"`) do not terminate the string. Verified: names, arithmetic, escaped braces,
dict indexing, and hole-free f-strings (`examples/fstrings.op`, test `fstrings`).

## Basalt `else if`

`if c1 { } else if c2 { } else { }` now lowers correctly. The statement-semicolon
normalizer no longer inserts a `;` between `else` and `if` (which previously produced
`else;if` and failed to parse), so chained else-if branches work. Test `basalt_else_if`.

## Opal string methods

`str` gains: `.upper()`, `.lower()`, `.strip()`, `.find(sub)` (char index or -1),
`.startswith(p)`, `.endswith(p)`, `.split(sep)` (returns a list; empty sep splits into
chars), `.replace(old, new)`. Added `Instr::Call3` for the 3-value `replace`
(receiver+2 args). Test `string_methods`.

## Opal dict.items() and `for k, v`

`d.items()` returns a list of `[key, value]` pair-lists. `for k, v in d.items() { ... }`
is a multi-target loop: each iteration destructures the pair into `k` and `v`. A
single-target `for pair in d.items()` yields the pair-lists themselves. Test
`dict_items_and_kv_for`; example `examples/dict_items.op`.

## Opal multi-argument print

`print(a, b, c)` joins arguments with single spaces (each converted via `str()`),
so `print("x", 1 + 2, "y")` -> `x 3 y`. `print()` is a blank line; single-arg unchanged.
Test `print_multiple_args`.

## Opal list comprehensions

`[EXPR for VAR in ITER]` and `[EXPR for VAR in ITER if COND]` are supported, lowered to an
accumulator list + a loop that appends `EXPR` (when `COND` passes). Comprehensions and
list literals are disambiguated by a depth-aware lookahead for a top-level `for`.
`range(a[,b])` is now also a **value** (a list), so it works as a comprehension source
and `for x in range(...)` still works. Nesting is supported. Example
`examples/comprehensions.op`; test `list_comprehensions`.

## Opal dict comprehensions

`{K: V for VAR in ITER (if COND)}` is supported, lowered to an accumulator dict + a loop
that inserts `acc[K] = V` (when `COND` passes). The `[`/`{`-literal vs comprehension
ambiguity is resolved by the same depth-aware `for` lookahead; the K:V slice is split at
its top-level `:`. Works with transform, filter, f-string keys, `range()` source, empty
sources; plain dict literals are unaffected. Example `examples/dict_comprehensions.op`;
test `dict_comprehensions`.

## Opal slicing

`container[start:end]` (step 1) works for **lists** and **strings**, with omitted bounds
(`xs[:2]`, `xs[3:]`, `xs[:]`), negative indices (`xs[-2:]`), and clamping/inversion to an
empty result. Lowered with `Instr::Slice` (pops end, start, container; sentinels for
omitted bounds). Postfix `[...]` is handled in the expression parser (after `atom`), so it
applies to literals and chained indexing/slicing too (`f[1][0]`, `[10,20,30][1:2]`).
Example `examples/slicing.op`; test `slicing`.

## Opal generators

A function whose body contains `yield` is a **generator**: calling it returns a lazy
iterator (`Val::Gen`, backed by a suspended VM task), not a value. `for x in gen()`
pulls values lazily via `Instr::GenNext` (used by both `for` and the `next(gen)` builtin,
which drives it statefully and returns 0 once exhausted). `yield expr`, `yield(expr)`,
and bare `yield` are all supported; the generator's frame resumes after each yield, so
loop/conditional state is preserved. Example `examples/generators.op`; test `generators`.

## Opal power and floor division

`**` (power) and `//` (floor division) are supported. `**` is right-associative and binds
tighter than `*`/`/` (so `2 * 3 ** 2 == 18`, `2 ** 3 ** 2 == 512`); negative exponents
return 0 (we stay in i64). `//` rounds toward negative infinity, matching Python
(`7//2==3`, `-7//2==-4`, `7//-2==-4`, `-7//-2==3`). Both lowered to `Instr::Pow`/
`Instr::FloorDiv`. Example `examples/arith_ops.op`; test `power_and_floor_div`.

## Basalt user-defined structs

Basalt programs can declare `struct Name { f: T, ... }`, construct (`let p: Point`),
and read/write fields (`p.x = 3`, `p.x`), including struct-pointer function params
(`fn area(r: ref Rect)`). Structs lower straight through to Flint's structs; the
semicolon normalizer is struct-aware (no `;` inside field lists, trailing `,` dropped).
Example `examples/basalt_structs.bas`; test `basalt_structs` (field round-trip,
struct-ref param, field update).

## Basalt fixed-size arrays

Basalt supports `let a: [i64; N]` fixed-size arrays that lower straight through to Flint's
arrays: indexed read/write (`a[i]`, `a[i] = v`), in-place update (`a[i] = a[i] + k`), and
arbitrary/sparse index access, all bounds-checked in the Flint backend. Example
`examples/basalt_arrays.bas`; test `basalt_arrays` (loop fill+sum, direct writes +
update, sparse writes).

## Opal numeric & sequence builtins

`sum(list)`, `min(x, y, ...)` / `max(...)` (variadic; a single list arg reduces the list),
`abs(x)`, `sorted(list)` (ascending, ints/bools), `enumerate(list)` -> `[[i, value], ...]`,
and `zip(a, b)` -> `[[a_i, b_i], ...]` (truncated to the shorter). All lower to builtin
Instr::Call/Call2; enumerate/zip build heap lists so they compose with `for k, v`.
Example `examples/builtins.op`; test `numeric_and_seq_builtins`.

## Basalt constants and enums

`const NAME = EXPR` and `enum Name { A, B, C = k, D }` are lowered to Flint constant
functions (`fn NAME() -> i64 { return EXPR; }`); references — bare `NAME`/`A`, or
`Name.CASE` — become zero-arg calls, so they work in expressions, `switch`, and
comparisons. Enum cases auto-increment from 0 unless an explicit `= k` is given (which
continues the sequence). `switch` works on the resulting integer values. Example
`examples/basalt_const_enum.bas`; test `basalt_const_enum_switch`.

## Opal type()/copy()/join()/expect()

- `type(x)` → type-name string (int/bool/str/list/dict/result/generator).
- `.copy()` → independent shallow copy of a list/dict (strings/scalars returned as-is).
- `sep.join(list)` → string joining each element's string form with `sep`
  (Python order: receiver is the separator, arg is the iterable).
- `expect(result, msg)` → unwrap Ok else a runtime error carrying `msg` (exception-free:
  the caller can still branch on `is_ok`/`is_err` first). Together with is_ok/is_err/
  unwrap/unwrap_err this rounds out structured error handling.
Example `examples/containers_misc.op`; test `type_copy_join_expect`.

## Opal dict mutation + any/all

- `d.pop(key)` removes and returns (errors if absent); `d.pop(key, default)` returns
  default when absent. (0-arg `list.pop()` still pops the last element.)
- `d.update(other)` overwrites existing keys and adds new ones from `other`.
- `d.setdefault(key, default)` returns the existing value, else inserts `default`.
- `any(list)` / `all(list)` test element truthiness (empty list: `any`=False, `all`=True).
Example `examples/dict_mutation.op`; test `dict_mutation_and_anyall`.

## Opal str.format and %-formatting

- `s.format(a, b, ...)` — `{}` auto-indexed and `{0}`/`{1}` positional placeholders;
  `{{`/`}}` escape braces; results formatted via each value's display form. Lowered with
  `Instr::StrFormat` (fmt string + args list).
- `fmt % args` — printf-style `%s` (display), `%d`/`%i` (integer), `%f` (integer, since
  Opal numbers are i64), `%%` (literal). `args` may be a single value or a list. The `%`
  operator still does integer modulo when the left operand is not a string.
Example `examples/formatting.op`; test `str_format`.

## Opal multiple assignment / unpacking

`a, b = 1, 2`, `a, b = b, a` (swap), `a, b = some_list`, and `let a, b = ...` all work.
The RHS is fully evaluated into a temp list first, then targets are assigned by index, so
swaps see the original values. Existing names are reused (not redeclared); new ones are
declared. Consistent with `for k, v in ...` destructuring. Example
`examples/unpacking.op`; test `multiple_assignment`.

## Opal sets

`set()` / `set(iterable)` build a set (a **deduplicated** heap list; membership uses value
equality). Operations: `.add(x)` (in place, ignores duplicates), `.contains(x)`,
`.union(other)`, `.intersection(other)`, `.difference(other)`; `len(set)` and iteration
work like lists. Example `examples/sets.op`; test `sets`.

## Opal tuples

`(a, b, ...)` builds an immutable **tuple** (distinct from a list: `VTAG_TUPLE`,
`type()`=tuple, `(1,2)==[1,2]` is `False`), `(e)` is grouping, `(e,)` is a 1-tuple, `()` is
the empty tuple. Indexing `t[i]`, `len(t)`, structural equality (`(1,2)==(1,2)`), display
`(1, 2, 3)` / `(5,)`, and tuple unpacking (`a, b = (10, 20)`) all work. Example
`examples/tuples.op`; test `tuples`.

## Opal list.index / list.count / reversed

- `xs.index(x)` → first index of `x` (runtime error if absent); works on lists and tuples.
- `xs.count(x)` → number of occurrences (0 if none).
- `reversed(seq)` → new list with elements reversed (accepts lists and tuples).
Example `examples/seq_methods.op`; test `seq_methods`.

## Basalt native strings

Basalt has a managed string type (on the in-binary GC heap): `str(cap)` builds one,
`.push(byte)`, `.append(other)`, `.len()` (char count), `.bytes()` (byte length),
`.eq(other)` (content equality), and `.cmp(other)` (lexicographic −1/0/1). Strings live
on the same heap as Vec and are traced by the GC. Example `examples/basalt_strings.bas`;
test `basalt_strings`.

## Basalt string literals

`"literal"` in Basalt now builds a managed string (no manual byte-push loop): a
pre-pass rewrites each literal into a generated `fn __bslitN() -> i64` that allocates a
string and pushes its bytes, and the literal site becomes a call to it. So
`let a = "hello"; a.len()`, `a.append(b)`, `a.eq(c)`, `a.cmp(d)` all work; literals also
pass as arguments. (`"abc".len()` direct method-on-literal chaining isn't supported — bind
to a variable first.) Example `examples/basalt_string_literals.bas`; test
`basalt_string_literals`.

## Flint-native strings

Flint (the no-GC tier) now has real string literals: a pre-pass (`flint_str::expand`)
rewrites each `"literal"` into a generated builder (`fn __fl_lit__N()`) that mmaps a
`[len:u64][bytes]` buffer, and appends Flint-written runtime helpers:
`str_len(s)`, `str_eq(a,b)`, `str_cat(a,b)`, `str_get(s,i)`. So Flint programs write
`let s = "hi"; str_len(s)` directly — length/equality/concatenation are first-class, no
manual byte pushes, and consistent with the family's `[len][bytes]` string layout.
Example `examples/flint_strings.fl`; test `flint_native_strings`.

## Opal method-on-literal / method-on-call chaining

Postfix methods work on any expression receiver, including literals and call results:
`"abc".len()`, `[1,2,3].len()`, `{...}.len()`, `"Hi".lower()`, `"a,b,c".split(",")`,
`mk().len()`, `mk().upper()`, and chained `"a b c".split(" ").len()`. `.len()` is now a
first-class method (the `len` keyword is accepted as a method name) dispatching by value
type. Example `examples/method_chain.op`; test `method_on_literal_and_call`.

## Opal user-defined classes

`class C { fn m(self, ...) { ... } }` defines a class. An instance is a **heap dict**
(fields are string keys); `C()` builds a fresh instance; methods compile to functions
`C__m(self, ...)` and `obj.m(args)` calls them with the receiver as `self`. Attribute
read `obj.attr` and assignment `obj.attr = v` (including read-modify-write
`self.n = self.n + by`) go through dict indexing. Fields/methods with args, multiple
classes, and mutation across calls all work. Example `examples/classes.op`; test
`classes`.

## Opal format specs + comments

`str.format` accepts specs after `:` — `{:>5}` (right), `{:<5}` (left), `{:^5}` (center),
`{:05d}` (zero-pad), arbitrary width, and `{index:spec}` (`"{0:>3}"`). `#` line comments
are supported (leading and trailing), including inside class bodies — covered by the
`comments` test (previously untested). Examples `examples/format_specs.op`; tests
`format_specs`, `comments`.

## Opal Result helpers (exception-free error model)

Alongside is_ok/is_err/unwrap/unwrap_err/expect:
- `ok(x)` / `err(x)` — construct a Result (Ok/Err).
- `unwrap_or(r, default)` — the Ok value, else default.
- `ok_val(r)` / `err_val(r)` — extract the payload (sentinel `0` when that variant is absent).
- `map_ok(r, delta)` / `map_err(r, delta)` — shift the Ok (resp. Err) payload by delta; the
  other variant passes through unchanged.
- `and_then(r, x)` — if `r` is Ok, continue with Ok(x); if Err, propagate the Err.
Example `examples/result_helpers.op`; test `result_helpers`.

## Basalt stdlib facades: string map + Result

Thin Basalt wrappers over the shared Flint cores ("write once in Flint, thin-wrap"):
- `std/basalt_strmap.fl` — string-keyed HashMap (`bsmap_new/put/get/len/free`) over
  `std/strmap.fl`; keys are Basalt managed strings (facade reads the object's
  `[len][data_ptr]` payload directly).
- `std/basalt_result.fl` — `Result<i64>` facade (`bres_ok/err/is_ok/is_err/unwrap/
  unwrap_err/unwrap_or`) over `std/result.fl` (one-word Result encoding).
Usage: `easyc --basalt app.bas --import std/strmap.fl --import std/basalt_strmap.fl`
(resp. result). Examples `examples/basalt_strmap.bas`, `examples/basalt_result.bas`;
tests `basalt_strmap_and_result_facades`, `basalt_result_facade`.

--------------------------------------------------------------------------------
## Family names (Tolkien-style phonological naming) & the core set

The languages share one **phonological** family identity: invented words built from a common "sound"
soft consonants + open vowels + a soft tail (-eth / -ael / -en / -ylth / -orn / -or / -ar / -il / -on,
**mixed**, never one dominant suffix), so they read as one speech-family like Tolkien's languages —
without a shared meaningful suffix and without borrowing real words.

Naming rule (enforced by a unit test):
- the **first letter matches the prototype language's initial** (Kotlin→K, Rust→R, Swift→S, Go→G, …);
  `flint` (systems tier) stands for itself (F);
- only that initial is shared — never the full prototype spelling (`kot/rust/swift`);
- no dictionary word is embedded (no `Jade`/`Vein`/`Gem`/`Stone`/`Ore`);
- one word, **≤ 10 letters**; no single 3-letter ending may dominate (>2 names).

The internal stable identifier (lowercase id), file extension, ABI, and module name are unchanged —
the family name is display-only.

**Active core (4, maintained):**

| id | family name | proto | role / signature mechanism |
|---|---|---|---|
| `flint` | **Faleth** | (systems) | systems tier, no GC, emits real static ELF; ABI systems endpoint; `export fn` library |
| `jade` | **Kael** | Kotlin | **null-safety `T?` + `Result` + `?` propagation** |
| `graphite` | **Ruven** | Rust | **compile-time ownership/borrow checking** |
| `quartz` | **Sylth** | Swift | **value semantics + ARC** (refcount, `deinit`, `weak`) |

**Frozen (docs-only, no further implementation):**

| id | family name | proto |
|---|---|---|
| `basalt` | Gorn | Go |
| `opal` | Pelor | Python |
| `mica` | Tir | TypeScript |
| `onyx` | Elvar | Erlang |
| `slate` | Corin | Clojure |
| `diamond` | Halen | Haskell |
| `amber` | Dorn | Dart |
| `fluorite` | Kelth | Koka |
| `spinel` | Saren | Scala |
| `obsidian` | Orin | OCaml |
| `tourmaline` | Jorath | Julia |
| `golike` | Gald | Go |
| `kotlinlike` | Kyrel | Kotlin |
| `dartlike` | Drac | Dart |

By default only the four core languages are registered; the legacy probes are gated behind
`plugin::set_legacy_langs(true)` (or the `legacy-langs` cargo feature) and stay frozen.
