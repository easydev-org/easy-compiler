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
| **Opal** `.op` | opal (欧泊) | Python-like | **bytecode VM** (interpreted) | v0 (this doc) |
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
