# Repository map (compiler & language family)

Per the project decision: **one main repository**, not one repo per language.

## The compiler/language repository

| Repo | Visibility | Contents |
|---|---|---|
| **`easy-lang-compiler`** (this repo) | **public** | The whole compiler & language family, as one monorepo. |

It contains, in one Cargo workspace:

* **Core foundation** (not plugins): the shared `ir::Instr`, the **pluggable backends**
  ([`target::Backend`](backends.md): cranelift native + portable WASM), the ELF writer,
  the `Nodule` runtime (per-domain heap + GC dispatch + `caps` interop) and the
  type ABI (`types` / `marshal` / `boundary`).
* **`earthvm`**: the external host VM that runs every language as a
  domain, with `Mode::Jit` / `Mode::Aot`.
* **Language frontends** — all 15: Flint, Basalt, Opal + Jade, Graphite, Quartz, Diamond,
  Amber, Fluorite, Onyx, Tourmaline, Slate, Mica, Spinel, Obsidian.
* **Plugin system**: `plugin::Language` trait + `Registry`, `plugin.toml` manifests,
  and the WASM plugin ABI (`wasm.rs`, execution engine = `wasmi`, wired as a seam).
* **Plugin SDK**: `sdk/easy-lang-sdk` (Rust → wasm32) and the `sdk/example-calc` example.

## Naming rules inside the repo

* Crate/package name: **`easy-lang-compiler`**; library crate name: **`easy_lang_compiler`**
  (paths are `easy_lang_compiler::…`); CLI binary: **`easyc`**.
* Host VM: **`earthvm`** (module `src/earthvm.rs`, type `EarthVm`, flags `--earthvm-*`).
* Every language is a **plugin** (`plugins/<name>/plugin.toml`), not a separate repo.

## Deliberately NOT separate repositories

The languages are too tightly coupled (shared IR/runtime/tests) to split into 15 repos now.
If a language ever needs independent versioning/maintenance it can be extracted from the
monorepo then — but the default is: **one public repo `easy-lang-compiler`**.
