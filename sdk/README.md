# easy language-plugin SDK

Write a new **language** for the easy compiler as an isolated, sandboxed **WASM plugin** —
no recompilation of `easyc`, no C ABI, all data in *our own format*.

```
sdk/
  easy-lang-sdk/    # Plugin trait + the C-free WASM plugin ABI (easy_abi/easy_check/easy_lower)
  example-calc/     # complete example plugin ("Calc": bare arithmetic -> func main(){print(42)})
```

## Writing a plugin

```rust
use easy_lang_sdk::{easy_lang_plugin, Plugin};
struct MyLang;
impl Plugin for MyLang {
    fn check(&self, src: &str) -> Result<(), &'static str> { if src.trim().is_empty() { Err("empty") } else { Ok(()) } }
    fn lower(&self, src: &str) -> Result<&'static str, &'static str> {
        // emit shared mini-IR text (the format easyc compiles to ir::Program)
        Ok("func main() { print(42) }")
    }
}
easy_lang_plugin!(MyLang);   // exports easy_abi / easy_check / easy_lower
```

## Build + install

```bash
rustup target add wasm32-unknown-unknown
cd sdk/example-calc && cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/example_calc.wasm ../../plugins/calc/

# plugins/calc/plugin.toml:
#   name = calc   ext = calc   abi = 1   gc = mark-sweep   kind = shared-ir
#   entry = example_calc.wasm
easyc --plugins                              # discovers + loads it
easyc --plugin-run calc /tmp/prog.calc       # check -> lower -> run on shared IR
```

## The ABI (C-free, our own format)

Host writes source at `SRC_BASE`, calls `easy_abi()->1`, `easy_check(len)->0|nonzero`,
`easy_lower(len)->len` (plugin wrote IR text at `OUT_BASE`). All over linear memory; the
lowered IR is the shared mini-syntax — our own format.

## Runtime support status

WASM is the **plugin distribution format** (sandboxed, portable, separately shipped). The
execution engine is **`wasmi`** — the mature pure-Rust engine — wired behind `WasmPlugin`
in `src/wasm.rs`. We do NOT hand-write a WASM interpreter (that would only run a toy subset).
Until `wasmi` is vendored into the offline `vendor/` set, plugins validate structurally
(magic/version/`easy_*` exports) and `check`/`lower` return an actionable
"wire the wasmi backend" error rather than pretending to execute.
