# Shared string ABI across the language family

## One canonical ABI, three internal encodings

Every family language treats `str` as a **value** with ONE cross-language representation, and each
backend may use a compact internal encoding in registers as long as it is unpacked at any boundary.

### Canonical ABI (the contract between languages / across FFI + IPC)
`str` is a 16-byte pair, align 8 (see `src/abi.rs`):

```
str  =  { ptr: u64, len: u64 }     // ptr -> first byte, len = byte count (UTF-8)
```

This is the single source of truth. The schema/type IR and `abi::layout_of(Type::Str)` define it, so
every language that crosses a boundary (FFI same-process, or IPC via `stub::Transport`) agrees
byte-for-byte. No `void*`, no null-termination convention, no per-language layout.

### Internal encodings (per backend, never cross a boundary un-normalized)
1. **Faleth (no-GC tier)** — `[len:u64][bytes...]` over an mmap'd region: `ptr` points at the length
   header; a string handle is that `ptr`. Bytes are stored one per i64 cell today. `str_len`,
   `str_get`, `str_eq`, `str_cat` are Faleth-written helpers over this layout.
   Normalizing to the canonical ABI: `(ptr + 8, len)` for byte-addressed consumers, or the marshal
   layer reads `len = *(u64*)ptr` then `bytes = ptr+8`.
2. **Kael / wasm registers** — packed `ptr<<32 | len` in a single i64 (the interpreter's `SVal::Str`
   is a plain `String`; the wasm/native backends pack into one i64). This is a *register* encoding
   valid only when `ptr < 2^32` and `len < 2^32`, which holds for literals in the data segment and
   for the data-segment bump heap. **It is never passed across a language boundary** — at the
   boundary it is unpacked to `(ptr, len)`.
3. **Interpreter** — an owned `String` value (`SVal::Str`).

### Rule
> Pack/unpack is a *local* optimization. Any call/return/IPC/marshal boundary carries the canonical
> `(ptr, len)` pair. So "sharing strings across languages" means sharing the `(ptr,len)` ABI, not a
> particular in-register bit-pattern.

## Why not unify on the packed form everywhere?
The packed `ptr<<32|len` cannot represent Faleth's mmap pointers (typically ~0x7f…, 47-bit) and is not
the ABI of systems consumers. Forcing it everywhere would either (a) constrain the allocator to a low
1 GiB window (fragile), or (b) lose length information. The `(ptr,len)` pair is the correct universal
contract; the packed form stays an internal Kael/wasm register trick.

## Conformance check
`tests/strings_abi.rs` pins `abi::layout_of(Type::Str)` to 16 bytes / align 8, so any change that
breaks the shared contract fails CI.
