//! Geode — the *external* heavy VM (JVM-like tier). Where **Nodule** is embedded
//! into a user binary (one process, one config), **Geode** is a persistent service
//! you *connect* to: it hosts many language frontends, compiles their source to the
//! shared `nodule::Instr` IR, runs them as isolated domains, and offers a JIT tier.
//! It is the "big crystal cavity you link against", distinct from the small mineral
//! body inside your own binary.
//!
//! v0: a language **registry** (name -> frontend), a `submit` API (source -> domain),
//! `run`, and a `submit_jit` path that reports whether a program went native. Geode
//! reuses Nodule's Domain/IR verbatim — the difference is the *deployment and role*
//! (external, multi-tenant, JIT-capable service), not a new object model.
//!
//! This is deliberately a skeleton that makes the inner/outer split concrete and
//! testable; a production Geode would add a wire protocol (connect over IPC/HTTP),
//! JIT code cache, and service lifecycle. Those hang off this same registry/run core.

use crate::managed::GcPolicy;
use crate::nodule::{compile_dartlike, compile_golike, compile_kotlinlike, Instr, Nodule};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A language frontend registered with the VM: source -> (nlocals, IR).
pub type Frontend = fn(&str) -> Result<(u16, Vec<Instr>), String>;

/// The external heavy VM: a persistent host for many languages.
pub struct Geode {
    /// registered languages: name -> frontend
    frontends: BTreeMap<String, Frontend>,
    /// per-language default GC policy
    policies: BTreeMap<String, GcPolicy>,
    /// the running image (reuses Nodule's multi-domain engine)
    pub vm: Nodule,
    /// log of submitted jobs: (language, name, went_native)
    pub jobs: Vec<Job>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub language: String,
    pub name: String,
    pub jitted: bool,
}

impl Geode {
    pub fn new(max_steps: u64) -> Self {
        Geode { frontends: BTreeMap::new(), policies: BTreeMap::new(), vm: Nodule::new(max_steps), jobs: Vec::new() }
    }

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
        let (nlocals, ir) = fe(source)?;
        let jitted = crate::jit::is_jittable(&ir);
        let id = self.vm.spawn(name, policy, nlocals, ir);
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), jitted });
        Ok(id)
    }

    /// Submit and run to completion in one call (single-tenant convenience).
    pub fn run_source(&mut self, lang: &str, name: &str, source: &str) -> Result<Vec<String>, String> {
        let id = self.submit(lang, name, source)?;
        self.vm.run().map_err(|e| format!("{:?}", e))?;
        Ok(self.vm.domains[id].out.clone())
    }

    /// Run all pending domains.
    pub fn run(&mut self) -> Result<(), String> { self.vm.run().map_err(|e| format!("{:?}", e)) }
}

/// The default registry: the three frontends we ship, each with a distinct default GC
/// policy — demonstrating "one VM, many languages, per-language policy".
pub fn default_geode(max_steps: u64) -> Geode {
    let mut g = Geode::new(max_steps);
    g.register("golike", compile_golike, GcPolicy::MarkSweep);
    g.register("kotlinlike", compile_kotlinlike, GcPolicy::RefcountCycle);
    g.register("dartlike", compile_dartlike, GcPolicy::Generational);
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
    fn unknown_language_rejected() {
        let mut g = default_geode(1000);
        assert!(g.submit("cobol", "x", "print(1)").is_err());
    }

    #[test]
    fn jit_tier_reported() {
        // The JIT tier is the numeric IR subset (no Print/IO). Geode reports whether a
        // submitted program could go native. `print(...)` emits a Print instr, so a
        // plain printed program is NOT jittable; a pure-numeric IR is.
        let mut g = default_geode(1000);
        g.submit("golike", "printed", "print(1 + 2)").unwrap();
        assert_eq!(g.jobs[0].jitted, false, "Print disqualifies native JIT in v0");
        // hand a pure numeric IR straight to the jittable check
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
        assert_eq!(g.vm.domains[recv_id].out, vec!["42".to_string()]);
    }

    #[test]
    fn per_language_gc_policy() {
        let mut g = default_geode(1000);
        g.submit("golike", "g", "print(1)").unwrap();
        g.submit("kotlinlike", "k", "println(2)").unwrap();
        g.submit("dartlike", "d", "write(3)").unwrap();
        // each domain got its language's default policy
        assert_eq!(g.vm.domains[0].policy, GcPolicy::MarkSweep);
        assert_eq!(g.vm.domains[1].policy, GcPolicy::RefcountCycle);
        assert_eq!(g.vm.domains[2].policy, GcPolicy::Generational);
    }
}
