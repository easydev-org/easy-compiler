//! WASM language-plugin **interface** (execution backend: `wasmi`).
//!
//! We deliberately do **not** hand-write a WebAssembly interpreter. A correct engine (control
//! flow, floats, bulk-memory, SIMD, saturating conversions …) is large, subtle, mature work —
//! reimplementing it would only ever run a toy subset. Instead this module is a thin seam:
//!
//!   * it keeps the plugin **ABI** (all over linear memory, our own format — no C structs),
//!   * it validates a `.wasm` module structurally (magic, version, the `easy_*` exports),
//!   * `WasmPlugin::check/lower` delegate to the `wasmi` backend **when it is wired in**.
//!
//! Until `wasmi` is vendored (it is not in the current offline `vendor/`), loading still
//! succeeds structurally so manifests/registry/`--plugins` keep working, but *executing* a
//! plugin returns a clear, actionable [`ENGINE_UNAVAILABLE`] error rather than pretending.
//!
//! ## Plugin ABI (unchanged; all over linear memory — our own format)
//!   * `easy_abi() -> i32`                must return [`PLUGIN_ABI`]
//!   * `easy_check(src_len: i32) -> i32`  0 = ok, non-zero = rejected
//!   * `easy_lower(src_len: i32) -> i32`  returns IR byte length; plugin wrote IR text at
//!                                        [`OUT_BASE`]
//! The host writes source bytes at [`SRC_BASE`]. The lowered text is the shared mini-IR syntax
//! (our own format), compiled by the normal pipeline.

use alloc::string::String;
use alloc::vec::Vec;

/// ABI version a wasm plugin must report.
pub const PLUGIN_ABI: i32 = 1;
/// Where the host places the source bytes in plugin memory.
pub const SRC_BASE: usize = 0;
/// Where the plugin must write lowered IR text.
pub const OUT_BASE: usize = 4096;

/// Human-readable marker of the execution backend state (surfaced in `--plugins`).
pub const ENGINE: &str = "pending wasmi backend";

/// The actionable message returned when a plugin is exercised without an engine.
pub const ENGINE_UNAVAILABLE: &str =
    "wasm execution engine unavailable: wire the `wasmi` backend (not in the offline vendor set)";

#[derive(Clone, Debug)]
pub struct WasmError(pub String);
impl core::fmt::Display for WasmError { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "wasm: {}", self.0) } }

// ---------------- Structural validation (no execution) ----------------

fn read_u32(b: &[u8], p: &mut usize) -> Result<u32, WasmError> {
    let mut r = 0u32; let mut s = 0;
    loop {
        let byte = *b.get(*p).ok_or_else(|| WasmError("eof in uleb".into()))?; *p += 1;
        r |= ((byte & 0x7f) as u32) << s;
        if byte & 0x80 == 0 { break; }
        s += 7;
        if s > 35 { return Err(WasmError("uleb too long".into())); }
    }
    Ok(r)
}

/// The names a module exports (parsed from the export section only — cheap, no execution).
pub fn export_names(bytes: &[u8]) -> Result<Vec<String>, WasmError> {
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" { return Err(WasmError("not a wasm module (bad magic)".into())); }
    if bytes[4..8] != [1, 0, 0, 0] { return Err(WasmError("unsupported wasm version".into())); }
    let mut names = Vec::new();
    let mut p = 8;
    while p < bytes.len() {
        let id = bytes[p]; p += 1;
        let size = read_u32(bytes, &mut p)? as usize;
        let end = p + size;
        if end > bytes.len() { return Err(WasmError("section overruns module".into())); }
        if id == 7 {
            let sec = &bytes[p..end];
            let mut q = 0usize;
            let n = read_u32(sec, &mut q)?;
            for _ in 0..n {
                let len = read_u32(sec, &mut q)? as usize;
                if q + len > sec.len() { return Err(WasmError("export name overruns".into())); }
                names.push(String::from_utf8_lossy(&sec[q..q + len]).into_owned()); q += len;
                q += 1;                       // kind
                let _idx = read_u32(sec, &mut q)?; // index
            }
        }
        p = end;
    }
    Ok(names)
}

/// Validate that `bytes` is a wasm module exporting the plugin ABI entry points.
pub fn validate_plugin(bytes: &[u8]) -> Result<Vec<String>, WasmError> {
    let names = export_names(bytes)?;
    for need in ["easy_abi", "easy_check", "easy_lower"] {
        if !names.iter().any(|n| n == need) {
            return Err(WasmError(alloc::format!("plugin missing export `{}`", need)));
        }
    }
    Ok(names)
}

// ---------------- Plugin handle (execution delegates to wasmi) ----------------

/// A structurally-validated wasm language plugin. `check`/`lower` run the module via the
/// `wasmi` backend — which is **not yet wired** here, so they return [`ENGINE_UNAVAILABLE`].
pub struct WasmPlugin {
    pub name: String,
    pub ext: String,
    bytes: Vec<u8>,
    exports: Vec<String>,
}

impl WasmPlugin {
    /// Load and structurally validate a wasm plugin (magic, version, `easy_*` exports).
    /// This does not require an execution engine.
    pub fn load(bytes: &[u8], name: &str, ext: &str) -> Result<WasmPlugin, WasmError> {
        let exports = validate_plugin(bytes)?;
        Ok(WasmPlugin { name: String::from(name), ext: String::from(ext), bytes: bytes.to_vec(), exports })
    }

    /// The module's export names (so callers can introspect without an engine).
    pub fn exports(&self) -> &[String] { &self.exports }

    /// Run `easy_check(src)`. Delegates to wasmi when available.
    pub fn check(&self, _src: &str) -> Result<(), WasmError> {
        // Hook point: instantiate `self.bytes` with wasmi, write src at SRC_BASE, call easy_check.
        Err(WasmError(ENGINE_UNAVAILABLE.into()))
    }

    /// Run `easy_lower(src)` → IR mini-syntax text. Delegates to wasmi when available.
    pub fn lower(&self, _src: &str) -> Result<String, WasmError> {
        // Hook point: instantiate with wasmi, write src at SRC_BASE, call easy_lower, read
        // OUT_BASE..OUT_BASE+len. (Kept as a seam so the engine can drop in without API churn.)
        Err(WasmError(ENGINE_UNAVAILABLE.into()))
    }
}

/// A [`crate::plugin::Language`] backed by a wasm module. Structural load works now; execution
/// needs the engine (see [`ENGINE_UNAVAILABLE`]). Its lowered IR (once the engine is wired)
/// compiles through the normal shared pipeline.
pub struct WasmLangPlugin {
    wasm: WasmPlugin,
    policy: crate::managed::GcPolicy,
}

impl WasmLangPlugin {
    pub fn load(bytes: &[u8], name: &str, ext: &str, policy: crate::managed::GcPolicy) -> Result<Self, WasmError> {
        Ok(WasmLangPlugin { wasm: WasmPlugin::load(bytes, name, ext)?, policy })
    }
}

impl crate::plugin::Language for WasmLangPlugin {
    fn name(&self) -> &str { self.wasm.name.as_str() }
    fn ext(&self) -> &str { self.wasm.ext.as_str() }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: self.policy, kind: crate::plugin::ExecKind::SharedIr }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        self.wasm.check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
    fn lower(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        let ir_text = self.wasm.lower(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, alloc::format!("{}", e)))?;
        crate::mini_ssa::compile_program(&ir_text, &crate::mini_ssa::Dialect { print_kw: "print" })
            .map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid wasm header + an export section naming easy_abi/easy_check/easy_lower
    /// (no code needed) — enough to exercise structural validation without an engine.
    fn stub_plugin_bytes() -> Vec<u8> {
        fn uleb(mut v: u32, out: &mut Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
        let mut m = Vec::new();
        m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1, 0, 0, 0]);
        // export section (id 7): 3 exports, each (name, kind=0 func, index)
        let mut ex = Vec::new(); uleb(3, &mut ex);
        for (i, name) in ["easy_abi", "easy_check", "easy_lower"].iter().enumerate() {
            uleb(name.len() as u32, &mut ex); ex.extend_from_slice(name.as_bytes()); ex.push(0x00); uleb(i as u32, &mut ex);
        }
        m.push(7); uleb(ex.len() as u32, &mut m); m.extend_from_slice(&ex);
        m
    }

    #[test]
    fn validates_exports_without_engine() {
        let b = stub_plugin_bytes();
        let p = WasmPlugin::load(&b, "demo", "dm").expect("structural load");
        assert!(p.exports().iter().any(|n| n == "easy_lower"));
        // execution is a deliberate seam: no engine wired => clear, actionable error.
        assert!(p.check("x").is_err());
        let e = p.lower("x").unwrap_err();
        assert!(alloc::format!("{}", e).contains("wasmi"), "error names the missing backend");
    }

    #[test]
    fn rejects_missing_exports() {
        // A wasm header with an empty export section must be rejected (no easy_* exports).
        let mut m = Vec::new(); m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1, 0, 0, 0]);
        m.push(7); m.push(1); m.push(0); // export section, size 1, count 0
        assert!(WasmPlugin::load(&m, "x", "y").is_err(), "missing easy_* exports rejected");
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(WasmPlugin::load(b"not wasm", "x", "y").is_err());
    }
}
