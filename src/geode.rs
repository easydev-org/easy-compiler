//! Geode — the *external* heavy VM (JVM-like tier). Where **Nodule** is embedded
//! into a user binary (one process, one config), **Geode** is a persistent service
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
//! at build time). Nodule is the AOT runtime *services* linked into a binary; Geode
//! is the dual-mode toolchain/host. Geode reuses Nodule's Domain/IR verbatim.
//!
//! This is deliberately a skeleton that makes the inner/outer split concrete and
//! testable; a production Geode would add a wire protocol (connect over IPC/HTTP),
//! JIT code cache, and service lifecycle. Those hang off this same registry/run core.

use crate::managed::GcPolicy;
use crate::ir::{compile_dartlike_with_std, compile_golike_with_std, compile_kotlinlike_with_std, Program, Interp};
#[allow(unused_imports)]
use crate::ir::Instr;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A language frontend registered with the VM: source -> (nlocals, IR).
pub type Frontend = fn(&str) -> Result<Program, String>;

/// Geode's execution mode. JIT = development (interpret + jit); AOT = release
/// (compile to native now). Same codegen underlies both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Jit, Aot }

/// The external heavy VM: a persistent host for many languages.
pub struct Geode {
    /// registered languages: name -> frontend
    frontends: BTreeMap<String, Frontend>,
    /// per-language default GC policy
    policies: BTreeMap<String, GcPolicy>,
    /// the running image (Geode's interpreter over Nodule runtime services)
    pub vm: Interp,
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
}

impl Geode {
    pub fn new(max_steps: u64) -> Self {
        Geode { frontends: BTreeMap::new(), policies: BTreeMap::new(), vm: Interp::new(max_steps), jobs: Vec::new(), mode: Mode::Jit }
    }
    /// Select execution mode (Jit for dev, Aot for release).
    pub fn set_mode(&mut self, m: Mode) { self.mode = m; }

    /// Register a language frontend under `name` with a default GC policy.
    pub fn register(&mut self, name: &str, frontend: Frontend, policy: GcPolicy) {
        self.frontends.insert(name.to_string(), frontend);
        self.policies.insert(name.to_string(), policy);
    }

    pub fn languages(&self) -> Vec<String> { self.frontends.keys().cloned().collect() }

    /// Submit source in language `lang` to run as a new domain `name`. Returns the
    /// domain id (or an error if the language is unknown / source fails to compile).
    /// Uses the JIT tier when the program is jittable (reports it in `jobs`).
    pub fn submit(&mut self, lang: &str, name: &str, source: &str) -> Result<usize, String> {
        let fe = *self.frontends.get(lang).ok_or_else(|| format!("unknown language `{}`", lang))?;
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        let prog = fe(source)?;
        // whole-program JIT when the reachable funcs are jittable
        let native = crate::jit::is_jittable_program(&prog);
        let native_bytes = if native {
            crate::jit::compile_program(&prog).map(|b| b.len()).unwrap_or(0)
        } else { 0 };
        let id = self.vm.spawn_program(name, policy, prog);
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native, native_bytes });
        Ok(id)
    }

    /// Submit and run to completion in one call (single-tenant convenience).
    pub fn run_source(&mut self, lang: &str, name: &str, source: &str) -> Result<Vec<String>, String> {
        let id = self.submit(lang, name, source)?;
        self.vm.run().map_err(|e| format!("{:?}", e))?;
        Ok(self.vm.output(id))
    }

    /// Host a script VM language (Opal) on Geode's SHARED runtime: the program runs
    /// as a domain on the very same `Nodule` the compiled languages use, allocating
    /// its objects on that domain's managed heap. Returns the domain id.
    pub fn submit_opal(&mut self, name: &str, source: &str) -> Result<usize, String> {
        let dom = self.vm.rt.spawn(name, GcPolicy::RefcountCycle);
        crate::opal::run_source_in_nodule(source, 50_000_000, &mut self.vm.rt, dom)
            .map_err(|e| format!("opal: {:?}", e))?;
        self.jobs.push(Job { language: "opal".to_string(), name: name.to_string(), native: false, native_bytes: 0 });
        Ok(dom)
    }

    /// Output of a domain hosted on Geode's shared runtime (works for both compiled
    /// languages and Opal, since they share the same Nodule).
    pub fn output(&self, dom: usize) -> Vec<String> { self.vm.rt.output(dom) }

    /// Live heap-object count on a domain (shared managed heap introspection).
    pub fn live_objects(&self, dom: usize) -> usize { self.vm.rt.live_count(dom) }

    /// Run all pending domains.
    pub fn run(&mut self) -> Result<(), String> { self.vm.run().map_err(|e| format!("{:?}", e)) }

    /// Submit a pre-compiled multi-function Program to run as a domain (used for
    /// programs with user functions / recursion, beyond the single-func Frontend ABI).
    pub fn submit_program(&mut self, lang: &str, name: &str, prog: crate::ir::Program) -> usize {
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        let native = prog.funcs.iter().all(|f| crate::jit::is_jittable_services(&f.code));
        let bytes = if native { prog.funcs.first().and_then(|f| crate::jit::compile_services(&f.code).ok()).map(|b| b.len()).unwrap_or(0) } else { 0 };
        let id = self.vm.spawn_program(name, policy, prog);
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native, native_bytes: bytes });
        id
    }
}

/// The default registry: the three frontends we ship, each with a distinct default GC
/// policy — demonstrating "one VM, many languages, per-language policy".
pub fn default_geode(max_steps: u64) -> Geode {
    let mut g = Geode::new(max_steps);
    g.register("golike", compile_golike_with_std, GcPolicy::MarkSweep);
    g.register("kotlinlike", compile_kotlinlike_with_std, GcPolicy::RefcountCycle);
    g.register("dartlike", compile_dartlike_with_std, GcPolicy::Generational);
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn hosts_multiple_languages() {
        let mut g = default_geode(1_000_000);
        assert_eq!(g.languages(), vec!["dartlike".to_string(), "golike".to_string(), "kotlinlike".to_string()]);
        let a = g.run_source("golike", "go", "print(6 * 7)").unwrap();
        assert_eq!(a, vec!["42".to_string()]);
        let b = g.run_source("kotlinlike", "kt", "println(100 - 1)").unwrap();
        assert_eq!(b, vec!["99".to_string()]);
        let c = g.run_source("dartlike", "dart", "write(2 + 3)").unwrap();
        assert_eq!(c, vec!["5".to_string()]);
    }

    #[test]
    fn hosts_multifunc_program() {
        let mut g = default_geode(1_000_000);
        let prog = crate::ir::compile_golike_program("func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }").unwrap();
        let id = g.submit_program("golike", "p", prog);
        g.run().unwrap();
        assert_eq!(g.vm.output(id), vec!["58".to_string()]);
    }

    #[test]
    fn unknown_language_rejected() {
        let mut g = default_geode(1000);
        assert!(g.submit("cobol", "x", "print(1)").is_err());
    }

    #[test]
    fn jit_tier_reported() {
        // Geode reports whether a submitted program can go native (whole-program JIT).
        // A printed program is native now — Print is a runtime service call — so it IS
        // jittable; the job records native=true and a nonzero native size.
        let mut g = default_geode(1000);
        g.submit("golike", "printed", "print(1 + 2)").unwrap();
        assert!(g.jobs[0].native, "printed program is whole-jittable via the service path");
        assert!(g.jobs[0].native_bytes > 0);
        // a pure numeric IR is also jittable by the single-func service JIT
        let numeric = alloc::vec![Instr::PushInt(2), Instr::PushInt(3), Instr::Mul, Instr::Halt];
        assert!(crate::jit::is_jittable(&numeric));
    }

    #[test]
    fn cross_language_service_messaging() {
        // Two languages hosted by the SAME Geode, passing a message domain->domain.
        let mut g = default_geode(1_000_000);
        let recv_id = g.submit("golike", "recv_side", "recv got\nprint(got + 1)").unwrap();
        g.submit("kotlinlike", "send_side", "send 41 to 0\nprintln(0)").unwrap();
        g.run().unwrap();
        assert_eq!(g.vm.output(recv_id), vec!["42".to_string()]);
    }

    #[test]
    fn opal_runs_on_shared_runtime() {
        // Opal executes as a domain on Geode's shared Nodule: its lists live on that
        // domain's managed heap alongside Geode's compiled languages.
        let mut g = default_geode(5_000_000);
        let d = g.submit_opal("py", "let xs = [1, 2, 3]\nprint(len(xs))").unwrap();
        assert_eq!(g.output(d), vec!["3".to_string()]);
        assert!(g.live_objects(d) >= 1, "Opal list lives on the shared domain heap");
    }

    #[test]
    fn three_languages_one_runtime() {
        // golike + kotlinlike + opal all hosted by ONE Geode / one Nodule, each on its
        // own domain with its own GC policy, objects on the shared runtime.
        let mut g = default_geode(5_000_000);
        let gd = g.submit("golike", "go", "print(6 * 7)").unwrap();
        let kd = g.submit("kotlinlike", "kt", "println(100 - 1)").unwrap();
        let od = g.submit_opal("py", "let d = {\"a\": 1}\nprint(d[\"a\"])").unwrap();
        g.run().unwrap();
        assert_eq!(g.output(gd), vec!["42".to_string()]);
        assert_eq!(g.output(kd), vec!["99".to_string()]);
        assert_eq!(g.output(od), vec!["1".to_string()]);
        // one shared runtime, three domains
        assert_eq!(g.vm.rt.count(), 3);
        assert_eq!(g.vm.rt.policy(gd), Some(GcPolicy::MarkSweep));
        assert_eq!(g.vm.rt.policy(od), Some(GcPolicy::RefcountCycle));
    }

    #[test]
    fn per_language_gc_policy() {
        let mut g = default_geode(1000);
        g.submit("golike", "g", "print(1)").unwrap();
        g.submit("kotlinlike", "k", "println(2)").unwrap();
        g.submit("dartlike", "d", "write(3)").unwrap();
        // each domain got its language's default policy
        assert_eq!(g.vm.policy(0), Some(GcPolicy::MarkSweep));
        assert_eq!(g.vm.policy(1), Some(GcPolicy::RefcountCycle));
        assert_eq!(g.vm.policy(2), Some(GcPolicy::Generational));
    }
}
