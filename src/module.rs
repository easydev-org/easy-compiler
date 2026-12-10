//! Family-wide module system — one neutral module IR shared by every easy language.
//!
//! The easy language family (Flint and future Java-like / Kotlin-like / Scala-like
//! languages) all lower their **exported surface** to THIS IR, and all import each
//! other's modules through it. A module is therefore language-neutral: a Flint
//! module can be imported by a Java-like module and vice versa, as long as both
//! target the same runtime (same `Ty`/`Type` layout), because:
//!
//!   * the *interface* is this IR (types + exported function signatures), and
//!   * the *calling convention* is the family ABI (`library.rs`, derived from the
//!     same `Ty`), so a cross-module call is a direct typed call (zero marshalling)
//!     when the runtimes are compatible, or marshals over the schema boundary when
//!     they are not.
//!
//! This mirrors the existing single-source-of-truth design: schema types lower to
//! `types::Type`; a language module's exports lower to `ModuleIr`. A language's
//! own compiler turns an imported `ModuleIr` into its native stubs (this repo does
//! it for Flint in `backend.rs`), and the same IR could drive a Java-like or
//! Kotlin-like backend without change.
//!
//! Text format (stable, line-oriented, trivially parseable from `no_std`):
//!
//! ```text
//! module vec
//!   lang flint
//!   struct Pair
//!     field a i64
//!     field b i64
//!   fn sum
//!     param p ref Pair
//!     ret i64
//! ```
//!
//! Importing languages resolve `module.func(...)` against the `fn` entries and use
//! `struct` layouts from the shared ABI.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::flint_ty::{parse_ty_text, Ty, TyCtx, StructDef};
use crate::frontend::{Block, Program};

/// One exported function of a module.
#[derive(Clone, Debug, PartialEq)]
pub struct ModFn {
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    /// Native body when this module was compiled from source in the SAME image
    /// (Flint -> Flint direct link). `None` for a foreign-language or
    /// separately-deployed module, whose calls go through the marshalled boundary.
    /// Never serialized: the text IR is interface-only.
    pub body: Option<Block>,
}

/// One exported struct (laid out by the shared ABI).
#[derive(Clone, Debug, PartialEq)]
pub struct ModStruct {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
}

/// The neutral, language-independent description of a module's public surface.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModuleIr {
    pub name: String,
    /// Source language tag ("flint", "java-like", ...). Informational; the IR is
    /// identical regardless, which is the whole point.
    pub lang: String,
    pub structs: Vec<ModStruct>,
    pub funcs: Vec<ModFn>,
}

fn ty_text(t: &Ty) -> String {
    match t {
        Ty::I64 => "i64".into(),
        Ty::Bool => "bool".into(),
        Ty::Struct(n) => n.clone(),
        Ty::Ref(i) => format!("ref {}", ty_text(i)),
        Ty::Array(e, n) => format!("[{}; {}]", ty_text(e), n),
    }
}

impl ModuleIr {
    /// Build a module IR from a parsed program: exported structs + `export fn`s
    /// become the public surface; every function body is retained for same-image
    /// native linking (`body: Some`).
    pub fn from_program(name: &str, lang: &str, prog: &Program) -> ModuleIr {
        let mut structs = Vec::new();
        for sd in &prog.structs {
            let mut fields = Vec::new();
            for (f, t) in &sd.fields {
                if let Ok(t) = parse_ty_text(t) { fields.push((f.clone(), t)); }
            }
            structs.push(ModStruct { name: sd.name.clone(), fields });
        }
        let mut funcs = Vec::new();
        for f in &prog.funcs {
            let mut params = Vec::new();
            for (pn, pt) in &f.params {
                if let Ok(t) = parse_ty_text(pt) { params.push((pn.clone(), t)); }
            }
            let ret = parse_ty_text(&f.ret_ty).unwrap_or(Ty::I64);
            funcs.push(ModFn { name: f.name.clone(), params, ret, body: Some(f.body.clone()) });
        }
        ModuleIr { name: name.to_string(), lang: lang.to_string(), structs, funcs }
    }

    /// Render the neutral text form. Any family language compiler parses this.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("module {}\n", self.name));
        out.push_str(&format!("  lang {}\n", self.lang));
        for st in &self.structs {
            out.push_str(&format!("  struct {}\n", st.name));
            for (f, t) in &st.fields {
                out.push_str(&format!("    field {} {}\n", f, ty_text(t)));
            }
        }
        for f in &self.funcs {
            out.push_str(&format!("  fn {}\n", f.name));
            for (p, t) in &f.params {
                out.push_str(&format!("    param {} {}\n", p, ty_text(t)));
            }
            out.push_str(&format!("    ret {}\n", ty_text(&f.ret)));
        }
        out
    }

    /// Parse the neutral text form (the inverse of `render`). Tolerant of blank
    /// lines; indentation is cosmetic.
    pub fn parse(src: &str) -> Result<ModuleIr, String> {
        let mut m = ModuleIr::default();
        let mut cur_struct: Option<ModStruct> = None;
        let mut cur_fn: Option<ModFn> = None;
        for raw in src.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.split_whitespace();
            let head = it.next().unwrap_or("");
            match head {
                "module" => {
                    m.name = it.next().unwrap_or("").to_string();
                }
                "lang" => {
                    m.lang = it.next().unwrap_or("").to_string();
                }
                "struct" => {
                    if let Some(s) = cur_struct.take() { m.structs.push(s); }
                    cur_struct = Some(ModStruct { name: it.next().unwrap_or("").to_string(), fields: Vec::new() });
                    cur_fn = None;
                }
                "field" => {
                    let fname = it.next().ok_or_else(|| "module: field needs a name".to_string())?;
                    let fty = it.collect::<Vec<_>>().join(" ");
                    let t = parse_ty_text(&fty)?;
                    let st = cur_struct.as_mut().ok_or_else(|| "module: field outside struct".to_string())?;
                    st.fields.push((fname.to_string(), t));
                }
                "fn" => {
                    if let Some(s) = cur_struct.take() { m.structs.push(s); }
                    if let Some(f) = cur_fn.take() { m.funcs.push(f); }
                    cur_fn = Some(ModFn { name: it.next().unwrap_or("").to_string(), params: Vec::new(), ret: Ty::I64, body: None });
                }
                "param" => {
                    let pname = it.next().ok_or_else(|| "module: param needs a name".to_string())?;
                    let pty = it.collect::<Vec<_>>().join(" ");
                    let f = cur_fn.as_mut().ok_or_else(|| "module: param outside fn".to_string())?;
                    f.params.push((pname.to_string(), parse_ty_text(&pty)?));
                }
                "ret" => {
                    let rty = it.collect::<Vec<_>>().join(" ");
                    let f = cur_fn.as_mut().ok_or_else(|| "module: ret outside fn".to_string())?;
                    f.ret = parse_ty_text(&rty)?;
                }
                other => return Err(format!("module: unexpected directive `{}`", other)),
            }
        }
        if let Some(s) = cur_struct.take() { m.structs.push(s); }
        if let Some(f) = cur_fn.take() { m.funcs.push(f); }
        Ok(m)
    }

    /// Merge this module's structs/types into a `TyCtx` (for layout resolution in
    /// the importing program). Returns an error on a conflicting redefinition.
    pub fn import_into(&self, ctx: &mut TyCtx) -> Result<(), String> {
        for st in &self.structs {
            if ctx.structs.contains_key(&st.name) {
                return Err(format!("module {}: struct {} already defined", self.name, st.name));
            }
            ctx.declare(StructDef { name: st.name.clone(), fields: st.fields.clone() });
        }
        Ok(())
    }

    pub fn func(&self, name: &str) -> Option<&ModFn> {
        self.funcs.iter().find(|f| f.name == name)
    }
}

/// A set of imported modules, keyed by module name — the importer's view.
#[derive(Default)]
pub struct ModuleSet {
    pub modules: BTreeMap<String, ModuleIr>,
}

impl ModuleSet {
    pub fn insert(&mut self, m: ModuleIr) {
        self.modules.insert(m.name.clone(), m);
    }

    /// Resolve `module.func` to its signature across all imported modules.
    pub fn resolve(&self, module: &str, func: &str) -> Option<&ModFn> {
        self.modules.get(module).and_then(|m| m.func(func))
    }

    /// Merge every imported module's structs into `ctx`.
    pub fn import_all(&self, ctx: &mut TyCtx) -> Result<(), String> {
        for m in self.modules.values() {
            m.import_into(ctx)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_render_parse() {
        let m = ModuleIr {
            name: "vec".into(),
            lang: "flint".into(),
            structs: alloc::vec![ModStruct { name: "Pair".into(), fields: alloc::vec![("a".into(), Ty::I64), ("b".into(), Ty::I64)] }],
            funcs: alloc::vec![ModFn {
                name: "sum".into(),
                params: alloc::vec![("p".into(), Ty::Ref(alloc::boxed::Box::new(Ty::Struct("Pair".into()))))],
                ret: Ty::I64, body: None,
            }],
        };
        let text = m.render();
        let back = ModuleIr::parse(&text).unwrap();
        assert_eq!(m, back);
    }

    #[test]
    fn resolves_cross_module_fn() {
        let m = ModuleIr {
            name: "mathx".into(), lang: "flint".into(), structs: alloc::vec![],
            funcs: alloc::vec![ModFn { name: "double".into(), params: alloc::vec![("x".into(), Ty::I64)], ret: Ty::I64, body: None }],
        };
        let mut set = ModuleSet::default();
        set.insert(m);
        let f = set.resolve("mathx", "double").unwrap();
        assert_eq!(f.ret, Ty::I64);
        assert!(set.resolve("mathx", "nope").is_none());
    }

    #[test]
    fn imports_structs_into_tyctx() {
        let m = ModuleIr {
            name: "geo".into(), lang: "java-like".into(),
            structs: alloc::vec![ModStruct { name: "Point".into(), fields: alloc::vec![("x".into(), Ty::I64)] }],
            funcs: alloc::vec![],
        };
        let mut ctx = TyCtx::new();
        m.import_into(&mut ctx).unwrap();
        assert!(ctx.structs.contains_key("Point"));
    }
}
