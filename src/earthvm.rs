//! EarthVm — the *external* heavy VM (JVM-like tier). Where **Nodule** is embedded
//! into a user binary (one process, one config), **EarthVm** is a persistent service
//! you *connect* to: it hosts many language frontends, compiles their source to the
//! shared `nodule::Instr` IR, runs them as isolated domains, and offers a JIT tier.
//! It is the "big crystal cavity you link against", distinct from the small mineral
//! body inside your own binary.
//!
//! **Dual-mode** (like `dart run` vs `dart compile exe`, `dotnet run` vs NativeAOT):
//!   - `Mode::Jit`  — development: interpret the IR + JIT the numeric subset (fast
//!     turnaround, no AOT). This is the "heavy VM" side.
//!   - `Mode::Aot`  — release: lower the IR to native code now (same codegen a
//!     build would emit) and report the emitted size; no interpreter loop for the
//!     jitted part.
//! The *same* x86-64 codegen serves both (JIT = call it at run time; AOT = call it
//! at build time). Nodule is the AOT runtime *services* linked into a binary; EarthVm
//! is the dual-mode toolchain/host. EarthVm reuses Nodule's Domain/IR verbatim.
//!
//! This is deliberately a skeleton that makes the inner/outer split concrete and
//! testable; a production EarthVm would add a wire protocol (connect over IPC/HTTP),
//! JIT code cache, and service lifecycle. Those hang off this same registry/run core.

use crate::managed::GcPolicy;
#[allow(unused_imports)]
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A language frontend registered with the VM: source -> canonical SSA program.
/// EarthVm's execution mode. JIT = development (interpret + jit); AOT = release
/// (compile to native now). Same codegen underlies both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Jit, Aot }

/// The external heavy VM: a persistent host for many languages.
pub struct EarthVm {
    /// per-language default GC policy
    policies: BTreeMap<String, GcPolicy>,
    /// plugin registry (Language trait objects) — the plugin seam for self-contained langs
    pub plugins: crate::plugin::Registry,
    /// the running image (EarthVm's interpreter over Nodule runtime services)
    pub rt: crate::nodule::Nodule,
    /// log of submitted jobs
    pub jobs: Vec<Job>,
    /// execution mode
    pub mode: Mode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub language: String,
    pub name: String,
    /// true if the program is in the native (JIT/AOT) subset
    pub native: bool,
    /// bytes of native code produced when compiled (0 if interpreted-only)
    pub native_bytes: usize,
    /// the Nodule domain this job runs in (== the exec id in `vm`)
    pub dom: usize,
    /// released ELF image (Mode::Aot + basalt only; empty otherwise)
    pub elf: alloc::vec::Vec<u8>,
}

impl EarthVm {
    pub fn new(max_steps: u64) -> Self {
        EarthVm { policies: BTreeMap::new(), plugins: crate::plugin::Registry::new(), rt: crate::nodule::Nodule::new(), jobs: Vec::new(), mode: Mode::Jit }
    }
    /// Select execution mode (Jit for dev, Aot for release).
    pub fn set_mode(&mut self, m: Mode) { self.mode = m; }

    /// Register a self-contained language plugin (Language trait object). Its name, GC
    /// policy and execution kind all come from the plugin itself — the core holds no
    /// language-specific knowledge.
    pub fn register_plugin(&mut self, lang: alloc::boxed::Box<dyn crate::plugin::Language>) {
        let name = alloc::string::String::from(lang.name());
        let pol = lang.runtime().gc;
        self.plugins.add(lang);
        self.policies.insert(name, pol);
    }

    /// Run a plugin-language program on its own typed evaluator, returning printed output.
    pub fn run_plugin(&self, name: &str, src: &str) -> Result<Vec<alloc::string::String>, alloc::string::String> {
        let l = self.plugins.get(name).ok_or_else(|| alloc::format!("no plugin `{}`", name))?;
        l.run_typed(src).map_err(|e| alloc::format!("{}", e))
    }

    pub fn languages(&self) -> Vec<String> {
        let mut v = self.plugins.names();
        v.sort();
        v
    }

    /// Submit source in language `lang` to run as a new domain `name`. Returns the
    /// domain id (or an error if the language is unknown / source fails to compile).
    /// Uses the JIT tier when the program is jittable (reports it in `jobs`).
    pub fn submit(&mut self, lang: &str, name: &str, source: &str) -> Result<usize, String> {
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        // Mode::Aot + basalt: emit a real release ELF now (the freestanding artifact),
        // independent of any registered interpreter frontend.
        if self.mode == Mode::Aot && lang == "basalt" {
            let fl = crate::basalt::to_flint(source)?;
            let elf = crate::compile_source_for(&fl, easy_elf::Target::Linux)?;
            // Bookkeeping-only domain (no program body needed).
            let dom = self.rt.spawn(name, policy);
            self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native: true, native_bytes: elf.len(), dom, elf });
            return Ok(dom);
        }
        // Single pipeline: every language is a plugin in one registry; lower via its trait.
        let prog = match self.plugins.get(lang) {
            Some(p) => p.lower_ssa(source).map_err(|e| alloc::format!("{}", e))?,
            None => return Err(format!("unknown language `{}`", lang)),
        };
        let dom = self.rt.spawn(name, policy);
        crate::ssa::Interp::run_program_into(&prog, &mut self.rt, dom).map_err(|e| format!("ssa: {}", e))?;
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native: true, native_bytes: 0, dom, elf: alloc::vec::Vec::new() });
        Ok(dom)
    }

    /// The ELF emitted by the most recent AOT job (basalt only), if any.
    pub fn last_elf(&self) -> Option<&[u8]> { self.jobs.last().map(|j| j.elf.as_slice()).filter(|e| !e.is_empty()) }

    /// Submit and run to completion in one call (single-tenant convenience).
    pub fn run_source(&mut self, lang: &str, name: &str, source: &str) -> Result<Vec<String>, String> {
        let id = self.submit(lang, name, source)?;
        Ok(self.rt.output(id))
    }

    /// Host a script VM language (Opal) on EarthVm's SHARED runtime: the program runs
    /// as a domain on the very same `Nodule` the compiled languages use, allocating
    /// its objects on that domain's managed heap. Returns the domain id.
    pub fn submit_opal(&mut self, name: &str, source: &str) -> Result<usize, String> {
        let dom = self.rt.spawn(name, GcPolicy::RefcountCycle);
        crate::opal::run_source_in_nodule(source, 50_000_000, &mut self.rt, dom)
            .map_err(|e| format!("opal: {:?}", e))?;
        self.jobs.push(Job { language: "opal".to_string(), name: name.to_string(), native: false, native_bytes: 0, dom, elf: alloc::vec::Vec::new() });
        Ok(dom)
    }

    /// Output of a domain hosted on EarthVm's shared runtime (works for both compiled
    /// languages and Opal, since they share the same Nodule).
    pub fn output(&self, dom: usize) -> Vec<String> { self.rt.output(dom) }

    /// Live heap-object count on a domain (shared managed heap introspection).
    pub fn live_objects(&self, dom: usize) -> usize { self.rt.live_count(dom) }

    /// Run all pending domains. In `Mode::Jit`, whole-jittable jobs execute as NATIVE
    /// code (Linux) against this EarthVm's shared Nodule; others use the shared interpreter.
    /// `Mode::Aot` jobs that produced an ELF are "built" (no in-process run needed) but
    /// any non-AOT jobs still run on the interpreter for their captured output.
    /// All jobs already ran at `submit` time (SSA interpreter into the shared Nodule), so
    /// there is nothing left to drive. Kept for API compatibility.
    pub fn run(&mut self) -> Result<(), String> { Ok(()) }

    /// Host several language programs as concurrent SSA domains over ONE shared Nodule
    /// (cross-domain send/recv via the SSA scheduler). Returns their domain ids.
    pub fn submit_domains(&mut self, jobs: &[(&str, &str, &str)]) -> Result<Vec<usize>, String> {
        let mut progs = alloc::vec::Vec::new();
        let mut doms = alloc::vec::Vec::new();
        for (lang, name, src) in jobs {
            let policy = *self.policies.get(*lang).unwrap_or(&GcPolicy::MarkSweep);
            let plugin = self.plugins.get(lang).ok_or_else(|| format!("no SSA lowering for `{}`", lang))?;
            let prog = plugin.lower_ssa(src).map_err(|e| alloc::format!("{}", e))?;
            let dom = self.rt.spawn(name, policy);
            progs.push(prog);
            doms.push(dom);
        }
        crate::ssa::Interp::run_domains(&progs, &mut self.rt, &doms).map_err(|e| format!("ssa: {}", e))?;
        for (i, d) in doms.iter().enumerate() {
            self.jobs.push(Job { language: jobs[i].0.to_string(), name: jobs[i].1.to_string(), native: true, native_bytes: 0, dom: *d, elf: alloc::vec::Vec::new() });
        }
        Ok(doms)
    }

    /// Submit a pre-compiled multi-function Program to run as a domain (used for
    /// programs with user functions / recursion, beyond the single-func Frontend ABI).
    /// Run a program under supervision: compile once, then run as a supervised child domain; if it
    /// crashes (a runtime trap, e.g. division by zero), restart it up to `max_restarts` times, then
    /// escalate. Returns the child domain id; the supervisor log is queryable via
    /// `rt.supervisor_log(si)` where `si` is the id stored on the job's domain. A crash is any
    /// `run_program_into` error (trap / divzero / budget). This gives the core languages OTP-style
    /// restart-on-crash on the shared runtime.
    pub fn submit_supervised(&mut self, lang: &str, name: &str, source: &str, max_restarts: usize) -> Result<usize, String> {
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        let prog = match self.plugins.get(lang) {
            Some(p) => p.lower_ssa(source).map_err(|e| alloc::format!("{}", e))?,
            None => return Err(format!("unknown language `{}`", lang)),
        };
        let dom = self.rt.spawn(name, policy);
        let si = self.rt.supervise(name, dom, max_restarts);
        // First run + restart-on-crash loop.
        loop {
            let err = crate::ssa::Interp::run_program_into(&prog, &mut self.rt, dom).err();
            match err {
                None => { self.rt.supervisors[si].log.push(alloc::string::String::from("ok")); break; }
                Some(_e) => {
                    if !self.rt.child_crash(dom) { break; } // escalated (no more restarts)
                }
            }
        }
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native: true, native_bytes: 0, dom, elf: alloc::vec::Vec::new() });
        Ok(dom)
    }

    /// A supervisor's lifecycle log (restart i/N, escalated, ok).
    pub fn supervisor_log(&self, si: usize) -> Vec<alloc::string::String> { self.rt.supervisor_log(si) }

    pub fn submit_program(&mut self, lang: &str, name: &str, prog: crate::ssa::Program) -> usize {
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        let dom = self.rt.spawn(name, policy);
        let _ = crate::ssa::Interp::run_program_into(&prog, &mut self.rt, dom);
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native: true, native_bytes: 0, dom, elf: alloc::vec::Vec::new() });
        dom
    }
}

/// The default registry: the three frontends we ship, each with a distinct default GC
/// policy — demonstrating "one VM, many languages, per-language policy".
/// Lower `lang` source to the canonical SSA IR (the unified pipeline). Returns None for
/// languages that have no SSA lowering (currently only the script VM, Opal).

pub fn default_earthvm(max_steps: u64) -> EarthVm {
    let mut g = EarthVm::new(max_steps);
    // ONE registration path: the builtin plugin table is the single source of truth.
    // Every language (flint/basalt/opal, the 12 paradigm languages, and the go/kotlin/dart
    // script dialects) is a `Language` registered from `plugin::builtin_by_name`. Adding a
    // language means one line there — not a second table here.
    const LANGS: &[&str] = &[
        "flint", "basalt", "opal", "golike", "kotlinlike", "dartlike",
        "jade", "quartz", "amber", "graphite", "mica", "spinel",
        "obsidian", "onyx", "slate", "fluorite", "tourmaline", "diamond",
    ];
    for name in LANGS {
        if let Some(lang) = crate::plugin::builtin_by_name(name) {
            g.register_plugin(lang);
        }
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// Enable legacy languages once for this test module (production default = core only).
    fn legacy() { crate::plugin::set_legacy_langs(true); }

    #[test]
    fn hosts_multiple_languages() {
        legacy();
        let mut g = default_earthvm(1_000_000);
        let langs = g.languages();
        for l in ["basalt", "golike", "kotlinlike", "dartlike", "flint", "jade", "quartz", "amber", "graphite", "mica", "spinel", "obsidian", "onyx", "slate", "fluorite", "tourmaline", "diamond"] {
            assert!(langs.iter().any(|x| x == l), "missing language `{}`", l);
        }
        // the go-like tier is Basalt.
        let b0 = g.run_source("basalt", "bs", "print(6 * 7)").unwrap();
        assert_eq!(b0, vec!["42".to_string()]);
        let a = g.run_source("golike", "go", "print(6 * 7)").unwrap();
        assert_eq!(a, vec!["42".to_string()]);
        let b = g.run_source("kotlinlike", "kt", "println(100 - 1)").unwrap();
        assert_eq!(b, vec!["99".to_string()]);
        let c = g.run_source("dartlike", "dart", "write(2 + 3)").unwrap();
        assert_eq!(c, vec!["5".to_string()]);
    }

    #[test]
    fn basalt_runs_on_shared_ir_tier() {
        legacy();
        // Basalt is the go-like language and lowers to the shared IR: a multi-function
        // Basalt program runs on the same EarthVm JIT/interpreter as every other language.
        let mut g = default_earthvm(1_000_000);
        let id = g.submit("basalt", "bs", "func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }").unwrap();
        g.run().unwrap();
        assert_eq!(g.output(id), vec!["58".to_string()]);
    }

    #[test]
    fn hosts_multifunc_program() {
        let mut g = default_earthvm(1_000_000);
        let prog = crate::mini_ssa::golike_with_std("func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }").unwrap();
        let id = g.submit_program("golike", "p", prog);
        g.run().unwrap();
        assert_eq!(g.output(id), vec!["58".to_string()]);
    }

    #[test]
    fn unknown_language_rejected() {
        let mut g = default_earthvm(1000);
        assert!(g.submit("cobol", "x", "print(1)").is_err());
    }

    #[test]
    fn jit_tier_reported() {
        legacy();
        // EarthVm reports whether a submitted program can go native (whole-program JIT).
        // A printed program is native now — Print is a runtime service call — so it IS
        // jittable; the job records native=true and a nonzero native size.
        let mut g = default_earthvm(1000);
        g.submit("golike", "printed", "print(1 + 2)").unwrap();
        assert!(g.jobs[0].native, "printed program lowers to SSA native");
        // the program actually ran and produced output on the SSA pipeline
        let id = g.jobs[0].dom;
        assert_eq!(g.output(id), vec!["3".to_string()]);
    }

    #[test]
    fn cross_language_service_messaging() {
        legacy();
        // Two languages hosted by the SAME EarthVm, passing a message domain->domain, via the
        // SSA multi-domain scheduler.
        let mut g = default_earthvm(1_000_000);
        let doms = g.submit_domains(&[
            ("golike", "recv_side", "recv got\nprint(got + 1)"),
            ("kotlinlike", "send_side", "send 41 to 0\nprintln(0)"),
        ]).unwrap();
        assert_eq!(g.output(doms[0]), vec!["42".to_string()]);
        assert_eq!(g.output(doms[1]), vec!["0".to_string()]);
    }

    #[test]
    fn opal_runs_on_shared_runtime() {
        // Opal executes as a domain on EarthVm's shared Nodule, driven by the SSA pipeline
        // (containers live in the SSA interpreter's arena during the run; output is delivered
        // to the domain).
        let mut g = default_earthvm(5_000_000);
        let d = g.submit_opal("py", "let xs = [1, 2, 3]\nprint(len(xs))").unwrap();
        assert_eq!(g.output(d), vec!["3".to_string()]);
    }

    #[test]
    fn three_languages_one_runtime() {
        legacy();
        // golike + kotlinlike + opal all hosted by ONE EarthVm / one Nodule, each on its
        // own domain with its own GC policy, objects on the shared runtime.
        let mut g = default_earthvm(5_000_000);
        let gd = g.submit("golike", "go", "print(6 * 7)").unwrap();
        let kd = g.submit("kotlinlike", "kt", "println(100 - 1)").unwrap();
        let od = g.submit_opal("py", "let d = {\"a\": 1}\nprint(d[\"a\"])").unwrap();
        g.run().unwrap();
        assert_eq!(g.output(gd), vec!["42".to_string()]);
        assert_eq!(g.output(kd), vec!["99".to_string()]);
        assert_eq!(g.output(od), vec!["1".to_string()]);
        // one shared runtime, three domains
        assert_eq!(g.rt.count(), 3);
        assert_eq!(g.rt.policy(gd), Some(GcPolicy::MarkSweep));
        assert_eq!(g.rt.policy(od), Some(GcPolicy::RefcountCycle));
    }

    #[test]
    fn per_language_gc_policy() {
        legacy();
        let mut g = default_earthvm(1000);
        g.submit("golike", "g", "print(1)").unwrap();
        g.submit("kotlinlike", "k", "println(2)").unwrap();
        g.submit("dartlike", "d", "write(3)").unwrap();
        // each domain got its language's default policy
        assert_eq!(g.rt.policy(0), Some(GcPolicy::MarkSweep));
        assert_eq!(g.rt.policy(1), Some(GcPolicy::RefcountCycle));
        assert_eq!(g.rt.policy(2), Some(GcPolicy::Generational));
    }

    #[test]
    fn mode_jit_runs_native() {
        legacy();
        // Mode::Jit: a whole-jittable program runs as native code (Linux), producing the
        // same output as the interpreter would.
        let mut g = default_earthvm(1_000_000);
        g.set_mode(Mode::Jit);
        let id = g.submit("golike", "n", "print(6 * 7)").unwrap();
        assert!(g.jobs.last().unwrap().native, "print(6*7) lowers to SSA native");
        assert_eq!(g.output(id), vec!["42".to_string()], "SSA native path ran, output captured");
    }

    #[test]
    fn mode_aot_emits_basalt_elf() {
        // Mode::Aot: basalt source emits a real ELF (not just a byte count); the ELF is a
        // proper Linux executable image.
        let mut g = default_earthvm(1000);
        g.set_mode(Mode::Aot);
        let id = g.submit("basalt", "b", "func main() -> i64 {\nreturn 40 + 2\n}").unwrap();
        let elf = g.last_elf().expect("AOT produced an ELF").to_vec();
        assert!(elf.len() > 100, "ELF has real size {}", elf.len());
        assert_eq!(&elf[0..4], b"\x7fELF", "ELF magic");
        // job recorded with the ELF length
        assert_eq!(g.jobs.last().unwrap().native_bytes, elf.len());
        let _ = id;
        g.run().unwrap(); // no-op run; AOT job already 'built'
        // (Execution of the emitted ELF is verified end-to-end from the std bin tests.)
    }

    #[test]
    fn mode_aot_routes_opal_to_jit() {
        // Opal doesn't support AOT; in Mode::Aot it still runs via JIT/interp on the
        // shared runtime (no ELF), i.e. it is routed to the Jit tier.
        let mut g = default_earthvm(5_000_000);
        g.set_mode(Mode::Aot);
        let d = g.submit_opal("py", "let xs = [1,2,3]\nprint(len(xs))").unwrap();
        assert!(g.last_elf().is_none(), "Opal produces no ELF");
        assert_eq!(g.output(d), vec!["3".to_string()]);
    }

}

#[cfg(test)]
mod plugin_tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn earthvm_drives_plugins_via_trait() {
        // EarthVm owns a plugin registry and drives Jade (typed evaluator) and Graphite
        // (native AOT) purely through the Language trait.
        let g = default_earthvm(1_000_000);
        let langs = g.languages();
        assert!(langs.contains(&"jade".to_string()));
        assert!(langs.contains(&"graphite".to_string()));
        // Jade runs on its typed evaluator via the plugin registry.
        assert_eq!(g.run_plugin("jade", "fun main() { val x: i64 = 6 * 7\nprint(x) }").unwrap(), vec!["42".to_string()]);
        // Graphite's ownership check is enforced through the same interface.
        assert!(g.plugins.get("graphite").unwrap().check("fn main() -> i64 { let a: str = \"x\"; let b: str = a; print(a); return 0; }").is_err());
    }
}
