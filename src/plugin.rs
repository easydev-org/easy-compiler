//! Language plugin contract — the seam that turns every family language into a
//! **self-contained, separately-maintainable unit** that the core (easyc / EarthVm) drives.
//!
//! Design: the *core* keeps only the foundation that other languages lower/compile onto:
//! the canonical SSA IR, the backend/ELF writer, the `Nodule` runtime (per-domain
//! heap + GC policy + `caps` interop) and the type ABI (`types`/`marshal`/`boundary`).
//! Everything else — each language's parser, checker, lowering strategy, and runtime
//! profile — is a [`Language`]. This module defines that trait and the value types a
//! language declares, so a language can be registered (and, later, dynamically loaded)
//! without touching the core.
//!
//! The trait is deliberately object-safe (`Box<dyn Language>`) so it can be backed by an
//! in-tree Rust module today and by a `cdylib`/WASM plugin behind a C-ABI vtable later.

use crate::ssa::Program;
use crate::managed::GcPolicy;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// A structured language error (no panics across the plugin boundary).
#[derive(Clone, Debug, PartialEq)]
pub struct LangError { pub phase: Phase, pub message: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase { Parse, TypeCheck, Ownership, Lower, Runtime }

impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = match self.phase { Phase::Parse => "parse", Phase::TypeCheck => "type", Phase::Ownership => "ownership", Phase::Lower => "lower", Phase::Runtime => "runtime" };
        write!(f, "{} error: {}", p, self.message)
    }
}
impl LangError {
    pub fn new(phase: Phase, msg: impl Into<String>) -> Self { LangError { phase, message: msg.into() } }
}

/// How a language maps its execution onto the shared runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeSpec {
    /// default per-domain GC policy for this language
    pub gc: GcPolicy,
    /// how the language is compiled/executed
    pub kind: ExecKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecKind {
    /// lowers to the shared IR and runs on the IR interpreter / JIT
    SharedIr,
    /// compiles to a native ELF via the shared backend (systems languages)
    NativeAot,
    /// has a bespoke typed evaluator with semantics the IR can't express yet
    /// (effects, HM, STM, actors …); still returns IR-compatible results for interop
    TypedEvaluator,
}

/// A language plugin: the five pieces (front-end, checker, lowering, runtime, caps)
/// behind one object. `check` + `lower` are the essential pair; `run_typed` is for
/// languages that (for now) execute on a bespoke evaluator rather than the shared IR.
pub trait Language {
    /// canonical name used by the registry / CLI (`"jade"`).
    fn name(&self) -> &str;
    /// file extension without the dot (`"jad"`).
    fn ext(&self) -> &str;
    /// the runtime profile (GC policy + execution kind).
    fn runtime(&self) -> RuntimeSpec;

    /// Static checks (types/ownership/effects…). MUST reject invalid programs.
    fn check(&self, src: &str) -> Result<(), LangError>;

    /// Lower to the shared SSA IR (`ssa::Program`). Languages on the typed-evaluator path
    /// may additionally lower a supported subset; return `Err` when they don't.
    fn lower(&self, src: &str) -> Result<Program, LangError>;

    /// Lower to the **canonical SSA IR** ([`crate::ssa::Program`]). This is the unified
    /// pipeline target; languages implement it as they migrate off the legacy stack IR.
    /// Default: not yet on SSA (callers fall back to [`lower`]).
    fn lower_ssa(&self, _src: &str) -> Result<crate::ssa::Program, LangError> {
        Err(LangError::new(Phase::Lower, "this language is not yet on the SSA IR"))
    }

    /// Run on the language's typed evaluator (used by the dedicated CLI/tests). Returns
    /// the program's printed output. Default: not supported on the shared-IR path.
    fn run_typed(&self, _src: &str) -> Result<Vec<String>, LangError> {
        Err(LangError::new(Phase::Runtime, "this language has no typed evaluator; run via shared IR"))
    }

    /// Compile to a native ELF (only [`ExecKind::NativeAot`] languages). Default: unsupported.
    fn compile_aot(&self, _src: &str, _target: easy_elf::Target) -> Result<Vec<u8>, LangError> {
        Err(LangError::new(Phase::Lower, "this language has no AOT path"))
    }

    /// Can this whole program go native via the shared JIT? (cheap default: no)
    fn is_jittable(&self, _src: &str) -> bool { false }
}

/// The registered language plugins, owned by the host (EarthVm / CLI). Replaces the old
/// `BTreeMap<String, fn>` with a map of boxed trait objects, so a plugin can carry state.
pub struct Registry {
    langs: alloc::collections::BTreeMap<String, alloc::boxed::Box<dyn Language>>,
}

impl Registry {
    pub fn new() -> Self { Registry { langs: alloc::collections::BTreeMap::new() } }
    pub fn add(&mut self, lang: alloc::boxed::Box<dyn Language>) {
        self.langs.insert(String::from(lang.name()), lang);
    }
    pub fn get(&self, name: &str) -> Option<&dyn Language> { self.langs.get(name).map(|b| &**b) }
    pub fn names(&self) -> Vec<String> { self.langs.keys().cloned().collect() }
    pub fn count(&self) -> usize { self.langs.len() }
}
impl Default for Registry { fn default() -> Self { Self::new() } }

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::string::ToString;
    use super::*;

    #[test]
    fn registry_drives_language_plugins() {
        // A registry of `Box<dyn Language>` — Jade and Graphite register as self-contained
        // plugins, and the core drives them purely through the trait (no knowledge of their
        // internals): name/ext/runtime profile, check, run.
        let mut reg = Registry::new();
        reg.add(crate::jade::plugin());
        reg.add(crate::graphite::plugin());
        assert!(reg.count() >= 2);

        // Jade: typed checks reject ill-typed; valid program runs through run_typed.
        let jade = reg.get("jade").expect("jade registered");
        assert_eq!(jade.ext(), "jad");
        assert!(jade.check("fun main() { val x: i64 = 1 + true\nprint(x) }").is_err(), "jade rejects int+bool");
        assert_eq!(jade.run_typed("fun main() { val x: i64 = 6 * 7\nprint(x) }").unwrap(), vec!["42".to_string()]);

        // Graphite: ownership checks reject use-after-move; AOT path produces a native ELF.
        let g = reg.get("graphite").expect("graphite registered");
        assert_eq!(g.runtime().kind, ExecKind::NativeAot);
        assert!(g.check("fn main() -> i64 { let a: str = \"hi\"; let b: str = a; print(a); return 0; }").is_err(), "graphite rejects use-after-move");
        let elf = g.compile_aot("fn main() -> i64 { let x: i64 = 20; let y: i64 = 22; print(x + y); }", easy_elf::Target::Linux).unwrap();
        assert_eq!(&elf[0..4], b"\x7fELF", "graphite compiles to native ELF via the plugin ABI");
    }
}

/// Generate a `Language` impl for a typed-evaluator language module that exposes
/// `pub fn check(&str) -> Result<(), E>` and `pub fn run(&str) -> Result<Vec<String>, E>`
/// (both `E: Display`). This keeps each language a self-contained plugin with a one-line
/// registration while giving the core only the `Language` surface.
#[macro_export]
macro_rules! plugin_typed_lang {
    ($check:path, $run:path, $struct:ident, $name:literal, $ext:literal, $gc:expr) => {
        pub struct $struct;
        impl $crate::plugin::Language for $struct {
            fn name(&self) -> &'static str { $name }
            fn ext(&self) -> &'static str { $ext }
            fn runtime(&self) -> $crate::plugin::RuntimeSpec {
                $crate::plugin::RuntimeSpec { gc: $gc, kind: $crate::plugin::ExecKind::TypedEvaluator }
            }
            fn check(&self, src: &str) -> Result<(), $crate::plugin::LangError> {
                $check(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
            }
            fn lower(&self, _src: &str) -> Result<$crate::ssa::Program, $crate::plugin::LangError> {
                Err($crate::plugin::LangError::new($crate::plugin::Phase::Lower, "typed-evaluator language; use run_typed"))
            }
            fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, $crate::plugin::LangError> {
                $run(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::Runtime, alloc::format!("{}", e)))
            }
        }
        pub fn plugin() -> alloc::boxed::Box<dyn $crate::plugin::Language> { alloc::boxed::Box::new($struct) }
    };
}

/// Like `plugin_typed_lang!`, but the language is on the **canonical SSA IR**: this also
/// implements `lower_ssa` (delegating to `$module::lower_ssa`) and marks the runtime kind
/// `SharedIr`, so `--plugin-run` uses the SSA pipeline.
#[macro_export]
macro_rules! plugin_ssa_lang {
    ($lower_ssa:path, $check:path, $run:path, $struct:ident, $name:literal, $ext:literal, $gc:expr) => {
        pub struct $struct;
        impl $crate::plugin::Language for $struct {
            fn name(&self) -> &'static str { $name }
            fn ext(&self) -> &'static str { $ext }
            fn runtime(&self) -> $crate::plugin::RuntimeSpec {
                $crate::plugin::RuntimeSpec { gc: $gc, kind: $crate::plugin::ExecKind::SharedIr }
            }
            fn check(&self, src: &str) -> Result<(), $crate::plugin::LangError> {
                $check(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
            }
            fn lower(&self, _src: &str) -> Result<$crate::ssa::Program, $crate::plugin::LangError> {
                Err($crate::plugin::LangError::new($crate::plugin::Phase::Lower, "SSA language; use lower_ssa"))
            }
            fn lower_ssa(&self, src: &str) -> Result<$crate::ssa::Program, $crate::plugin::LangError> {
                $lower_ssa(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::Lower, e))
            }
            fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, $crate::plugin::LangError> {
                $run(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::Runtime, alloc::format!("{}", e)))
            }
        }
        pub fn plugin() -> alloc::boxed::Box<dyn $crate::plugin::Language> { alloc::boxed::Box::new($struct) }
    };
}

// ---------------- On-disk plugin manifest (plugin.toml) ----------------
//
// Each language plugin is described by a small manifest so it can be discovered,
// versioned and installed independently. In-tree plugins are all `builtin`; a future
// `cdylib`/WASM plugin points `entry` at its shared object. The core reads the manifest
// (name/ext/gc/kind/abi) and binds the registry entry — no recompilation of easyc.

#[derive(Clone, Debug, PartialEq)]
pub struct PluginManifest {
    pub name: String,
    pub ext: String,
    pub version: String,
    pub abi: u32,
    pub gc: GcPolicy,
    pub kind: ExecKind,
    /// "builtin" = compiled into easyc; otherwise a path to a .so/.wasm (future).
    pub entry: String,
}

/// The ABI version a plugin must declare to be loadable by this core.
pub const PLUGIN_ABI: u32 = 1;

/// A tiny `key = value` TOML-subset parser (line-oriented; no nesting needed for manifests).
pub fn parse_manifest(text: &str) -> Result<PluginManifest, LangError> {
    let mut name = String::new(); let mut ext = String::new(); let mut version = String::from("0.0.0");
    let mut abi = PLUGIN_ABI; let mut gc = GcPolicy::MarkSweep; let mut kind = ExecKind::TypedEvaluator;
    let mut entry = String::from("builtin");
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') { continue; }
        let (k, v) = match line.split_once('=') { Some((k, v)) => (k.trim(), v.trim().trim_matches('"')), None => continue };
        match k {
            "name" => name = String::from(v),
            "ext" => ext = String::from(v),
            "version" => version = String::from(v),
            "abi" => abi = v.parse().unwrap_or(0),
            "gc" => gc = match v { "refcount" | "refcount+cycle" => GcPolicy::RefcountCycle, "generational" => GcPolicy::Generational, _ => GcPolicy::MarkSweep },
            "kind" => kind = match v { "shared-ir" => ExecKind::SharedIr, "native-aot" => ExecKind::NativeAot, _ => ExecKind::TypedEvaluator },
            "entry" => entry = String::from(v),
            _ => {}
        }
    }
    if name.is_empty() || ext.is_empty() {
        return Err(LangError::new(Phase::Parse, "plugin manifest needs `name` and `ext`"));
    }
    Ok(PluginManifest { name, ext, version, abi, gc, kind, entry })
}

/// The plugin host: discovers manifests and registers the matching builtin plugins.
/// (Dynamic loading of `entry != "builtin"` is a later step; here we validate ABI and bind
/// builtins by name so "install = drop a manifest in the dir" already works for in-tree langs.)
pub struct PluginHost { pub manifests: Vec<PluginManifest> }

impl PluginHost {
    /// Parse all manifests in a directory given as `(path, contents)` pairs (so this works in
    /// `no_std` — the caller supplies file contents). Rejects ABI mismatches.
    pub fn from_manifests(files: &[(String, String)]) -> Result<PluginHost, LangError> {
        let mut manifests = Vec::new();
        for (_path, text) in files {
            let m = parse_manifest(text)?;
            if m.abi != PLUGIN_ABI { return Err(LangError::new(Phase::Parse, alloc::format!("plugin `{}` abi {} != core {}", m.name, m.abi, PLUGIN_ABI))); }
            manifests.push(m);
        }
        Ok(PluginHost { manifests })
    }

    /// The manifest for a language name.
    pub fn find(&self, name: &str) -> Option<&PluginManifest> { self.manifests.iter().find(|m| m.name == name) }

    /// Register every manifest into the registry. Builtin entries bind the in-tree plugin;
    /// `entry` ending in `.wasm` binds a WASM plugin loaded from the supplied byte map
    /// (name -> wasm bytes). ABI is already validated for all manifests at `from_manifests`.
    pub fn register_all(&self, reg: &mut Registry, wasm: &[(String, alloc::vec::Vec<u8>)]) {
        for m in &self.manifests {
            if m.entry == "builtin" {
                if let Some(lang) = builtin_by_name(&m.name) { reg.add(lang); }
            } else if m.entry.ends_with(".wasm") {
                if let Some((_, bytes)) = wasm.iter().find(|(n, _)| n == &m.name) {
                    if let Ok(p) = crate::wasm::WasmLangPlugin::load(bytes, &m.name, &m.ext, m.gc) {
                        reg.add(alloc::boxed::Box::new(p));
                    }
                }
            }
        }
    }

    /// Register every builtin manifest's plugin into a registry (dynamic `entry` skipped/future).
    pub fn register_builtins(&self, reg: &mut Registry) {
        for m in &self.manifests {
            if m.entry != "builtin" { continue; }
            if let Some(lang) = builtin_by_name(&m.name) { reg.add(lang); }
        }
    }
}

/// Map a manifest name to the in-tree plugin factory (the builtin plugin catalogue).
/// A minimal `Language` backed by one `lower_ssa` closure — used to bring the few
/// languages that predate the plugin trait (flint / basalt / opal / the go-kotlin-dart
/// script dialects) into the SAME registry, so there is exactly one language table.
pub struct FnLang {
    pub name: &'static str,
    pub ext: &'static str,
    pub gc: GcPolicy,
    pub lower: fn(&str) -> Result<Program, String>,
}

impl Language for FnLang {
    fn name(&self) -> &str { self.name }
    fn ext(&self) -> &str { self.ext }
    fn runtime(&self) -> RuntimeSpec { RuntimeSpec { gc: self.gc, kind: ExecKind::SharedIr } }
    fn check(&self, _src: &str) -> Result<(), LangError> { Ok(()) }
    fn lower(&self, _src: &str) -> Result<Program, LangError> {
        Err(LangError::new(Phase::Lower, "use lower_ssa"))
    }
    fn lower_ssa(&self, src: &str) -> Result<Program, LangError> {
        (self.lower)(src).map_err(|e| LangError::new(Phase::Lower, e))
    }
}

/// The single source of truth: every builtin language, by name, as a `Language`.
/// Adding a language = adding one line here (no other table to update).
/// The **core languages** the family actively implements and maintains (the first-priority five).
/// Everything else is a paradigm probe: kept in docs only, frozen (no new features), and registered
/// ONLY when legacy is enabled (`plugin::set_legacy_langs(true)` / the `legacy-langs` feature).
///
///   * Flint    (.fl)  — systems tier, no GC; the only language that emits real static ELF / links
///                       as a library; the ABI's systems endpoint.
///   * Jade     (.jad) — Kotlin/Swift lineage: null-safety (`T?`) + `Result` + `?` propagation.
///   * Graphite (.gra) — Rust/Nim lineage: compile-time ownership/borrow checking.
///   * Quartz   (.qtz) — Swift lineage: value semantics + ARC (refcount, `deinit`, `weak`).
///   * Basalt   (.bas) — Go lineage: goroutine-style concurrency + runtime compiled into the binary;
///                       its standard-library facades (string/number maps, Result).
/// **Display names** — the family is themed as magic ores; every language gets a two-word fantasy
/// name (a "magic ore"). These names are for humans/docs/CLI; the internal stable identifier
/// (lowercase, e.g. `flint`) and the file extension / ABI / module name are unchanged, so the ABI
/// and existing tooling keep working. The entries under `CORE_LANGUAGES` are the core set.
/// The prototype language each family language draws from (for the display-name rule). `flint` is
/// the systems tier and stands for itself.
pub fn prototype(id: &str) -> &'static str {
    match id {
        "flint" => "Flint", "jade" => "Kotlin", "graphite" => "Rust", "quartz" => "Swift",
        "basalt" => "Go", "opal" => "Python", "mica" => "TypeScript", "onyx" => "Erlang",
        "slate" => "Clojure", "diamond" => "Haskell", "amber" => "Dart", "fluorite" => "Koka",
        "spinel" => "Scala", "obsidian" => "OCaml", "tourmaline" => "Julia",
        "golike" => "Go", "kotlinlike" => "Kotlin", "dartlike" => "Dart",
        _ => "",
    }
}

/// The **magic-ore display name** — one fused mineral word (invented root + a real ore suffix
/// `-ite`/`-ine`/`-ium`, as fantasy minerals are coined: pyrite/selenite/kyanite...). Rule (per spec):
///   * the FIRST LETTER matches the prototype language's initial (Kotlin→K, Rust→R, Swift→S, Go→G…);
///     `flint` stands for itself (F);
///   * only that initial is shared — never the full `kot/rust/swift` spelling;
///   * the root is coined, not a dictionary word (no `Jade`/`Vein`/`Gem`);
///   * the whole fused word is <= 10 letters.
/// The internal id / extension / ABI / module name are unchanged (this is display-only).
pub fn display_name(id: &str) -> &'static str {
    // Tolkien-style *phonological* family: invented words sharing one "sound" (soft consonants +
    // open vowels + a soft tail cluster: -eth/-ael/-en/-ylth/-orn/-or/-ar/-il/-on), so they read as
    // one speech-family WITHOUT a shared meaningful suffix (no all -ite, no dictionary words).
    // Rule: first letter = prototype initial (flint=F stands for itself); <=10 letters; one word.
    match id {
        "flint"      => "Faleth",  // 6   F  (systems tier, no GC, emits ELF)
        "jade"       => "Kael",    // 4   K=Kotlin
        "graphite"   => "Ruven",   // 5   R=Rust
        "quartz"     => "Sylth",   // 5   S=Swift
        "basalt"     => "Gorn",    // 4   G=Go
        "opal"       => "Pelor",   // 5   P=Python
        "mica"       => "Tir",     // 3   T=TypeScript
        "onyx"       => "Elvar",   // 5   E=Erlang
        "slate"      => "Corin",   // 5   C=Clojure
        "diamond"    => "Halen",   // 5   H=Haskell
        "amber"      => "Dorn",    // 4   D=Dart
        "fluorite"   => "Kelth",   // 5   K=Koka
        "spinel"     => "Saren",   // 5   S=Scala
        "obsidian"   => "Orin",    // 4   O=OCaml
        "tourmaline" => "Jorath",  // 6   J=Julia
        "golike"     => "Gald",    // 4   G=Go
        "kotlinlike" => "Kyrel",   // 5   K=Kotlin
        "dartlike"   => "Drac",    // 4   D=Dart
        _ => "Unknown Ore",
    }
}

/// The two-word magic-ore display name for `id`, matching the internal identifier.
pub fn ore_name(id: &str) -> &'static str { display_name(id) }

pub const CORE_LANGUAGES: &[&str] = &["flint", "jade", "graphite", "quartz", "basalt"];

/// Resolve a **user-visible language name** to the internal id. Accepts the family name
/// (case-insensitive, e.g. "Kael"/"kael") and, for backward tooling, the internal id itself. This is
/// how the CLI (`--ssa`, `--run`, `--wasm`) names languages: by their magic name, not a legacy id.
pub fn resolve_lang(name: &str) -> Option<&'static str> {
    const ALL: &[&str] = &["flint","jade","graphite","quartz","basalt","opal","mica","onyx","slate",
        "diamond","amber","fluorite","spinel","obsidian","tourmaline","golike","kotlinlike","dartlike"];
    let low = name.to_ascii_lowercase();
    for id in ALL {
        if *id == low { return Some(id); }
        if display_name(id).to_ascii_lowercase() == low { return Some(id); }
    }
    None
}

/// Map a file extension (lowercase, without the dot) to a language id, using the **family name**
/// (e.g. "kael" -> jade, "gorn" -> basalt). Legacy extensions (.jad/.gra/.qtz/.bas/.fl) are accepted
/// as silent aliases so existing files keep working — but the canonical, documented extension is the
/// family name.
pub fn lang_from_ext(ext: &str) -> Option<&'static str> {
    let e = ext.to_ascii_lowercase();
    // canonical: family-name extension
    for id in CORE_LANGUAGES {
        if display_name(id).to_ascii_lowercase() == e { return Some(id); }
    }
    // silent legacy aliases (not shown anywhere)
    Some(match e.as_str() {
        "fl" => "flint", "jad" => "jade", "gra" => "graphite", "qtz" => "quartz", "bas" => "basalt",
        "op" => "opal", "onx" | "onyx" => "onyx", "slt" => "slate", "dia" => "diamond",
        "amb" => "amber", "flu" => "fluorite", "spn" => "spinel", "obs" => "obsidian", "tou" => "tourmaline",
        _ => return None,
    })
}

/// The user-visible **name** for a language id (the family name). Used in errors/help so no legacy
/// id is shown.
pub fn lang_label(id: &str) -> &'static str { display_name(id) }

/// True if `name` is one of the core languages.
pub fn is_core_language(name: &str) -> bool { CORE_LANGUAGES.iter().any(|n| *n == name) }

/// Runtime switch for legacy (non-core) languages. Default OFF: only the core languages are
/// registered, so the legacy paradigm probes stay frozen (docs-only). Tests/history can opt in with
/// `set_legacy_langs(true)`. (An atomic keeps this `no_std`-safe and lets integration tests enable it
/// without changing the shipped default.)
static LEGACY_ENABLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Enable/disable legacy languages at runtime (for tests / historical runs). Product default: off.
pub fn set_legacy_langs(on: bool) { LEGACY_ENABLED.store(on, core::sync::atomic::Ordering::Relaxed); }

fn legacy_enabled() -> bool {
    #[cfg(feature = "legacy-langs")]
    { true }
    #[cfg(not(feature = "legacy-langs"))]
    { LEGACY_ENABLED.load(core::sync::atomic::Ordering::Relaxed) }
}

pub fn builtin_by_name(name: &str) -> Option<alloc::boxed::Box<dyn Language>> {
    // Core languages are always available; every other (legacy paradigm probe) is frozen and only
    // resolves when the `legacy-langs` feature is enabled (default off).
    if !is_core_language(name) && !legacy_enabled() { return None; }
    Some(match name {
        // Function-pointer languages wrapped into the same trait.
        "flint" => alloc::boxed::Box::new(FnLang { name: "flint", ext: "fl", gc: GcPolicy::MarkSweep, lower: crate::flint_ssa::lower_ssa }),
        "basalt" => alloc::boxed::Box::new(FnLang { name: "basalt", ext: "bas", gc: GcPolicy::MarkSweep, lower: crate::basalt::to_ssa }),
        "opal" => alloc::boxed::Box::new(FnLang { name: "opal", ext: "op", gc: GcPolicy::RefcountCycle, lower: crate::opal::to_ssa }),
        "golike" => alloc::boxed::Box::new(FnLang { name: "golike", ext: "go", gc: GcPolicy::MarkSweep, lower: crate::mini_ssa::golike_with_std }),
        "kotlinlike" => alloc::boxed::Box::new(FnLang { name: "kotlinlike", ext: "kt", gc: GcPolicy::RefcountCycle, lower: crate::mini_ssa::kotlinlike_with_std }),
        "dartlike" => alloc::boxed::Box::new(FnLang { name: "dartlike", ext: "dart", gc: GcPolicy::Generational, lower: crate::mini_ssa::dartlike_with_std }),
        // Trait-object languages.
        "jade" => crate::jade::plugin(),
        "graphite" => crate::graphite::plugin(),
        "quartz" => crate::quartz::plugin(),
        "diamond" => crate::diamond::plugin(),
        "amber" => crate::amber::plugin(),
        "fluorite" => crate::fluorite::plugin(),
        "onyx" => crate::onyx::plugin(),
        "slate" => crate::slate::plugin(),
        "mica" => crate::mica::plugin(),
        "spinel" => crate::spinel::plugin(),
        "obsidian" => crate::obsidian::plugin(),
        "tourmaline" => crate::tourmaline::plugin(),
        _ => return None,
    })
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use alloc::vec;
    use alloc::string::ToString;

    #[test]
    fn parses_and_loads_plugin_manifests() {
        let files = vec![
            ("plugins/jade/plugin.toml".to_string(), "name = jade\next = jad\nabi = 1\ngc = mark-sweep\nkind = typed-eval\nentry = builtin".to_string()),
            ("plugins/graphite/plugin.toml".to_string(), "name = graphite\next = gra\nabi = 1\ngc = mark-sweep\nkind = native-aot\nentry = builtin".to_string()),
        ];
        let host = PluginHost::from_manifests(&files).unwrap();
        assert_eq!(host.manifests.len(), 2);
        assert_eq!(host.find("graphite").unwrap().kind, ExecKind::NativeAot);
        let mut reg = Registry::new();
        host.register_builtins(&mut reg);
        assert!(reg.get("jade").is_some() && reg.get("graphite").is_some());
    }

    #[test]
    fn ore_names_follow_the_naming_rule() {
        // Phonological family names: one invented word, <=10 letters, first letter = prototype
        // initial; NOT a full prototype spelling, NOT a dictionary word, and NOT sharing one
        // dominant suffix (the whole point is a shared "sound", not a shared meaningful ending).
        let ids = ["flint","jade","graphite","quartz","basalt","opal","mica","onyx","slate","diamond",
                   "amber","fluorite","spinel","obsidian","tourmaline","golike","kotlinlike","dartlike"];
        for id in ids {
            let name = display_name(id);
            let letters = name.chars().filter(|c| c.is_ascii_alphabetic()).count();
            assert!(letters <= 10, "{} -> `{}` must be <=10 letters (got {})", id, name, letters);
            assert!(!name.contains(' ') && !name.contains('-'), "{} -> `{}` must be one word", id, name);
            let proto = prototype(id);
            assert!(!proto.is_empty(), "{} has a prototype", id);
            let want = proto.chars().next().unwrap().to_ascii_lowercase();
            let got = name.chars().next().unwrap().to_ascii_lowercase();
            assert_eq!(got, want, "{} -> `{}` must start with prototype `{}` initial '{}'", id, name, proto, want);
            let lower = name.to_ascii_lowercase();
            for bad in ["kotlin","rust","swift","jade","vein","gem","stone","ore","python","scala","ocaml"] {
                assert!(!lower.contains(bad), "{} -> `{}` must not embed `{}`", id, name, bad);
            }
        }
        // No single suffix may dominate: at most 2 names may share any 3-letter ending.
        let tails: alloc::vec::Vec<alloc::string::String> = ids.iter().map(|id| {
            let n = display_name(id).to_ascii_lowercase();
            let cs: alloc::vec::Vec<char> = n.chars().collect();
            cs[cs.len().saturating_sub(3)..].iter().collect()
        }).collect();
        for t in &tails {
            let c = tails.iter().filter(|x| *x == t).count();
            assert!(c <= 2, "ending `{}` used {} times — too uniform", t, c);
        }
        assert_eq!(display_name("nope"), "Unknown Ore");
        assert!(is_core_language("flint") && is_core_language("jade")
                && is_core_language("graphite") && is_core_language("quartz"));
        assert!(!is_core_language("opal"));
        // spot-check the four core initials: K/R/S/G (flint exempt, stands for itself)
        assert_eq!(display_name("jade").chars().next().unwrap(), 'K');
        assert_eq!(display_name("graphite").chars().next().unwrap(), 'R');
        assert_eq!(display_name("quartz").chars().next().unwrap(), 'S');
        assert_eq!(display_name("basalt").chars().next().unwrap(), 'G');
    }

    #[test]
    fn rejects_abi_mismatch() {
        let files = vec![("p.toml".to_string(), "name = x\next = y\nabi = 999".to_string())];
        assert!(PluginHost::from_manifests(&files).is_err(), "ABI mismatch must be rejected");
    }
}

#[cfg(test)]
mod wasm_host_tests {
    use super::*;
    use alloc::vec;
    use alloc::string::{String, ToString};

    #[test]
    fn host_registers_wasm_plugin_from_manifest() {
        // A manifest whose entry is a .wasm file registers a structurally-validated wasm
        // plugin in the registry (same Language interface as a builtin). Execution requires
        // the wasmi backend (not wired offline), so lower() reports the engine seam clearly.
        fn stub() -> alloc::vec::Vec<u8> {
            fn uleb(mut v: u32, out: &mut alloc::vec::Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
            let mut m = alloc::vec::Vec::new(); m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1,0,0,0]);
            let mut ex = alloc::vec::Vec::new(); uleb(3, &mut ex);
            for (i, name) in ["easy_abi","easy_check","easy_lower"].iter().enumerate() { uleb(name.len() as u32,&mut ex); ex.extend_from_slice(name.as_bytes()); ex.push(0); uleb(i as u32,&mut ex); }
            m.push(7); uleb(ex.len() as u32, &mut m); m.extend_from_slice(&ex); m
        }
        let manifests = vec![("demo.toml".to_string(), "name = demo\next = dm\nabi = 1\ngc = mark-sweep\nkind = shared-ir\nentry = demo.wasm".to_string())];
        let host = PluginHost::from_manifests(&manifests).unwrap();
        let mut reg = Registry::new();
        host.register_all(&mut reg, &[("demo".to_string(), stub())]);
        let p = reg.get("demo").expect("wasm plugin registered via manifest");
        assert_eq!(p.ext(), "dm");
        // structural load works; execution is the wasmi seam.
        assert!(p.lower("x").is_err(), "execution needs the wasmi backend");
    }
}
