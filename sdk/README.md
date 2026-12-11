# easy language-plugin SDK

Write a new **language** for the easy compiler as an isolated, sandboxed **WASM plugin** —
no recompilation of `easyc`, no C ABI, and all data in *our own format*.

## Layout

```
sdk/
  easy-lang-sdk/    # the SDK: `Plugin` trait + the WASM plugin ABI exports
  example-calc/     # a complete example plugin ("Calc": bare arithmetic expressions)
```

## Writing a plugin

```rust
use easy_lang_sdk::{easy_lang_plugin, Plugin};

struct MyLang;
impl Plugin for MyLang {
    fn check(&self, src: &str) -> Result<(), &'static str> {
        if src.trim().is_empty() { Err("empty") } else { Ok(()) }
    }
    fn lower(&self, src: &str) -> Result<String, &'static str> {
        // emit the shared mini-IR text (the same format easyc compiles to ir::Program)
        Ok(format!("func main() {{ print({}) }}", src.trim()))
    }
}
easy_lang_plugin!(MyLang);   // exports easy_abi / easy_check / easy_lower
```

## Build (target: wasm32)

```bash
rustup target add wasm32-unknown-unknown
cd sdk/example-calc && cargo build --release --target wasm32-unknown-unknown
# -> target/wasm32-unknown-unknown/release/example_calc.wasm
```

The SDK is `no_std` on wasm32 (no external deps, no wasm-bindgen). On the host it builds
with std so the plugin logic is unit-testable (`cargo test` in the SDK).

## Install

Drop the `.wasm` next to a manifest:

```
plugins/calc/
  plugin.toml      # name = calc, ext = calc, abi = 1, entry = example_calc.wasm
  example_calc.wasm
```

`easyc --plugins` will discover it, validate `abi`, load the wasm, and register it like any
built-in language: `easyc --run calc file.calc` compiles its lowered IR on the shared runtime.

## The plugin ABI (C-free, our own format)

The core writes source bytes at `SRC_BASE` and calls:
- `easy_abi() -> i32`                 must return `1`
- `easy_check(len) -> i32`            `0` = ok, non-zero = rejected
- `easy_lower(len) -> i32`            returns IR length; plugin wrote IR text at `OUT_BASE`

The lowered IR is the shared mini-syntax — **our own format**, not a C struct or foreign ABI.
