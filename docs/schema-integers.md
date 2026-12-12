# Width-carrying integers across the family (schema ↔ every language)

The schema/DDL/proto surfaces and Faleth now share the **same integer model**:
`Int { bits, signed }` with `bits ∈ {8,16,32,64}` and `signed ∈ {true,false}`,
plus `bool` (1 byte). Aliases `usize`/`size`/`uint`=`u64`, `isize`/`int`=`i64`,
`byte`=`u8`. `i128`/`u128` are rejected everywhere (two-register ABI, not yet).

## Verified: all three surfaces agree byte-for-byte

```schema
struct Packed { a: u8, b: u16, c: i32, d: u64, e: bool }
```
```ddl
table Packed { a: u8, b: u16, c: i32, d: u64, e: bool }
```
```proto
message Packed { a: u8 = 1, b: u16 = 2, c: i32 = 3, d: u64 = 4, e: bool = 5 }
```

`easyc --layout` / `--surface-layout ddl|proto` all print the identical layout:
`size=24 align=8`, offsets `u8@0, u16@2, i32@4, u64@8, bool@16`. So a type
defined once is laid out identically no matter which surface declares it — the
foundation of zero-marshalling layout sharing and of marshalling agreement.

## The important subtlety: layout ≠ representation

There are two *different* questions, and they have different answers:

1. **Layout / ABI** (shared, exact): `u8` is **1 byte** in a struct, `i16` is 2,
   etc. Both sides of a boundary lay the struct out identically. This is fixed and
   non-negotiable — it is what makes a shared memory region or a marshalled buffer
   decode identically.

2. **In-language representation** (language-specific): what a given runtime puts
   a `u8` *in*. This is where languages legitimately differ:

   | surface type | Faleth (system) | Python-like | Java/Kotlin-like | Scala-like |
   |---|---|---|---|---|
   | `u8`  | `u8` (0..255)            | `int` 0..255            | `UByte`/`byte`(widen)   | `Byte`(widen) |
   | `u16` | `u16`                    | `int` 0..65535          | `UShort`                | `Short` |
   | `u32` | `u32`                    | `int` 0..2^32-1         | `UInt` / `Int`(widen)   | `Int`(as u32) |
   | `i8`  | `i8` (-128..127)         | `int` -128..127         | `Byte`                  | `Byte` |
   | `u64` | `u64`                    | `int` (arbitrary prec.) | `ULong` / `Long`(widen) | `Long`(as u64) |
   | `bool`| `bool`                   | `bool`                  | `Boolean`               | `Boolean` |

   A **Python-like** runtime has one big-integer `int`; it does not need `u8` at
   all in memory. It reads the schema field as `int` and **enforces the schema's
   closed unsigned range** (`0..=255` for `u8`) on values it receives — exactly a
   Python `Struct.pack('B', x)` / `array('B')` semantic. On the wire it
   just reads/writes the 1 byte the schema dictates.

## Why this is safe (and honest)

- The **bytes** are unambiguous: the schema fixes width+sign; `marshal.rs` encodes
  precisely `bits/8` little-endian bytes and zero/sign-extends on decode (verified:
  `u8`→1 byte, `u16`→2, `i32`→4 with sign preserved).
- Each language maps the schema int to its **native** type and enforces the range
  **at the boundary** (clamp/reject on decode). No language is forced to adopt
  another's representation.
- `i128`/`u128` are the exception where "closed unsigned range / big-int" trickery
  is not portable, so they are explicitly unsupported (not silently truncated).

## What a Python-like runtime must implement (per the schema)

1. Parse the neutral module/schema IR (it already carries `Int{bits,signed}`).
2. Map each to its native `int`, tagging the **closed range** for validation.
3. For marshalled calls: `decode` reads `bits/8` bytes LE, widens to `int`,
   checks range; `encode` writes the low `bits/8` bytes (range-checked first).
4. For a shared-memory region: read/write the exact byte width at the agreed
   offset (the schema layout above). Its `int` never appears on the wire — only
   the width-correct bytes do.

So: **the schema is the single source of truth for width/sign; each language maps
it to its own type.** Faleth uses true `u8`/`i16`/…; a Python-like language uses
`int` with boundary range checks; a Java-like language uses `Byte`/`UShort`/
widened `Int`. The bytes always match.
