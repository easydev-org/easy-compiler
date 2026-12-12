# Faleth integer & pointer types

## Pointers are `usize`, not `i64`

A pointer/address (including `ref T`) is a **64-bit unsigned address** — an
explicit-width value the backend keeps in a general register (our targets are
64-bit, so `usize == u64`). It is *represented* as an 8-byte word; the earlier
`i64` was just "the default word". Semantically it is `usize` / `u64`.

`syscall(n, a1..a6) -> i64` stays **signed** on purpose: Linux returns `-errno`
(negative) for failures, so the raw return must be signed. Use `p < 0` to detect a
failed `mmap`; convert a successful address to a pointer (it's positive).

## Integer types

| category | types | notes |
|---|---|---|
| signed | `i8 i16 i32 i64` | two's complement |
| unsigned | `u8 u16 u32 u64` | |
| alias | `size` / `usize` / `uint` = `u64` | pointer-width unsigned |
| alias | `int` / `isize` = `i64` | pointer-width signed |
| alias | `byte` = `u8` | |
| bool | `bool` | 1 byte in memory, 0/1 in a register |

`i128`/`u128`: **not yet** — they require a two-register ABI (separate work).
`parse_ty_text` rejects them with a clear message.

## Widths are real

- **Layout** uses the true width and alignment: `u8`=1/1, `u16`=2/2, `u32`=4/4,
  `u64`=8/8, `bool`=1/1. So mixed-width struct fields no longer overlap.
- **Loads/stores** use the exact width (`load.i8/i16/i32/i64`), zero/sign-extending
  on load according to signedness. Assignment to a narrow variable **wraps**
  (store `-1` into `u8`/`byte` → `255`).
- **Arithmetic** operates on 64-bit registers (operands are widened). An operation
  is **unsigned** if any integer operand is unsigned, so `u64_val > 1` and unsigned
  division work even against a signed literal.

Verified by `examples/ints.fl`: `u8/u16/u32/i8/i16/i32` fields hold their extremes
without overlap, `u64` max compares/divide as unsigned, `byte` wraps — returns 10.

## Design note (why ints stay i64 in registers, not narrow)

Keeping every local in a 64-bit register and only narrowing at *memory* boundaries
is the same choice Zig/LLVM make for a simple value model; it avoids partial-width
register bookkeeping. The observable semantics (layout width, signedness, wrapping)
are exact; only the register representation is widened.
