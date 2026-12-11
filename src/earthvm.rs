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
use crate::ir::{compile_dartlike_with_std, compile_golike_with_std, compile_kotlinlike_with_std, Program, Interp};
#[allow(unused_imports)]
use crate::ir::Instr;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A language frontend registered with the VM: source -> (nlocals, IR).
pub type Frontend = fn(&str) -> Result<Program, String>;

/// The **go-like language is Basalt**: registered with EarthVm under `basalt`, this
/// frontend lowers Basalt source to the shared mini-IR (see `crate::basalt::to_ir_program`).
/// Basalt additionally has an AOT path to a standalone ELF (`--basalt`, `Mode::Aot`);
/// on EarthVm's JIT tier it runs as one more language over the shared runtime.
fn compile_basalt_ir(src: &str) -> Result<Program, String> { crate::basalt::to_ir_program(src) }

/// EarthVm's execution mode. JIT = development (interpret + jit); AOT = release
/// (compile to native now). Same codegen underlies both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Jit, Aot }

/// The external heavy VM: a persistent host for many languages.
pub struct EarthVm {
    /// registered languages: name -> frontend
    frontends: BTreeMap<String, Frontend>,
    /// per-language default GC policy
    policies: BTreeMap<String, GcPolicy>,
    /// plugin registry (Language trait objects) — the plugin seam for self-contained langs
    pub plugins: crate::plugin::Registry,
    /// the running image (EarthVm's interpreter over Nodule runtime services)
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
    /// the Nodule domain this job runs in (== the exec id in `vm`)
    pub dom: usize,
    /// released ELF image (Mode::Aot + basalt only; empty otherwise)
    pub elf: alloc::vec::Vec<u8>,
}

impl EarthVm {
    pub fn new(max_steps: u64) -> Self {
        EarthVm { frontends: BTreeMap::new(), policies: BTreeMap::new(), plugins: crate::plugin::Registry::new(), vm: Interp::new(max_steps), jobs: Vec::new(), mode: Mode::Jit }
    }
    /// Select execution mode (Jit for dev, Aot for release).
    pub fn set_mode(&mut self, m: Mode) { self.mode = m; }

    /// Register a language frontend under `name` with a default GC policy.
    pub fn register(&mut self, name: &str, frontend: Frontend, policy: GcPolicy) {
        self.frontends.insert(name.to_string(), frontend);
        self.policies.insert(name.to_string(), policy);
    }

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
        let mut v: Vec<String> = self.frontends.keys().cloned().collect();
        for n in self.plugins.names() { if !v.contains(&n) { v.push(n); } }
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
            // Still spawn a domain so the job has an id (and for unified bookkeeping).
            let trivial = crate::ir::Program { funcs: alloc::vec![crate::ir::Func { name: "main".into(), nparams: 0, nlocals: 0, code: alloc::vec![crate::ir::Instr::Halt] }] };
            let dom = self.vm.spawn_program(name, policy, trivial);
            self.vm.mark_done(dom);
            self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native: true, native_bytes: elf.len(), dom, elf });
            return Ok(dom);
        }
        let fe = *self.frontends.get(lang).ok_or_else(|| format!("unknown language `{}`", lang))?;
        let prog = fe(source)?;
        let native = crate::jit::is_jittable_program(&prog);
        let native_bytes = if native { crate::jit::compile_program(&prog).map(|b| b.len()).unwrap_or(0) } else { 0 };
        let dom = self.vm.spawn_program(name, policy, prog);
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native, native_bytes, dom, elf: alloc::vec::Vec::new() });
        Ok(dom)
    }

    /// The ELF emitted by the most recent AOT job (basalt only), if any.
    pub fn last_elf(&self) -> Option<&[u8]> { self.jobs.last().map(|j| j.elf.as_slice()).filter(|e| !e.is_empty()) }

    /// Submit and run to completion in one call (single-tenant convenience).
    pub fn run_source(&mut self, lang: &str, name: &str, source: &str) -> Result<Vec<String>, String> {
        let id = self.submit(lang, name, source)?;
        self.vm.run().map_err(|e| format!("{:?}", e))?;
        Ok(self.vm.output(id))
    }

    /// Host a script VM language (Opal) on EarthVm's SHARED runtime: the program runs
    /// as a domain on the very same `Nodule` the compiled languages use, allocating
    /// its objects on that domain's managed heap. Returns the domain id.
    pub fn submit_opal(&mut self, name: &str, source: &str) -> Result<usize, String> {
        let dom = self.vm.rt.spawn(name, GcPolicy::RefcountCycle);
        crate::opal::run_source_in_nodule(source, 50_000_000, &mut self.vm.rt, dom)
            .map_err(|e| format!("opal: {:?}", e))?;
        self.jobs.push(Job { language: "opal".to_string(), name: name.to_string(), native: false, native_bytes: 0, dom, elf: alloc::vec::Vec::new() });
        Ok(dom)
    }

    /// Output of a domain hosted on EarthVm's shared runtime (works for both compiled
    /// languages and Opal, since they share the same Nodule).
    pub fn output(&self, dom: usize) -> Vec<String> { self.vm.rt.output(dom) }

    /// Live heap-object count on a domain (shared managed heap introspection).
    pub fn live_objects(&self, dom: usize) -> usize { self.vm.rt.live_count(dom) }

    /// Run all pending domains. In `Mode::Jit`, whole-jittable jobs execute as NATIVE
    /// code (Linux) against this EarthVm's shared Nodule; others use the shared interpreter.
    /// `Mode::Aot` jobs that produced an ELF are "built" (no in-process run needed) but
    /// any non-AOT jobs still run on the interpreter for their captured output.
    pub fn run(&mut self) -> Result<(), String> {
        if self.mode == Mode::Jit {
            // Snapshot the exec ids to try natively (whole-program JIT).
            // Only jobs that are real Interp execs AND jittable (Opal jobs live directly
            // on rt and have no exec; AOT jobs already built an ELF).
            let ids: alloc::vec::Vec<usize> = self.jobs.iter()
                .filter(|j| j.elf.is_empty() && j.native && !j.language.eq_ignore_ascii_case("opal"))
                .map(|j| j.dom).collect();
            for exec_id in ids {
                let prog = self.vm.program_of(exec_id);
                if !crate::jit::is_jittable_program(&prog) { continue; }
                // Cross-domain messaging (Send/Recv) is cooperative & multi-domain; keep it
                // on the shared interpreter for correct ordering/wake semantics.
                if prog.funcs.iter().any(|f| f.code.iter().any(|i| matches!(i, crate::ir::Instr::Send(_) | crate::ir::Instr::Recv))) { continue; }
                if let Ok(bytes) = crate::jit::compile_program(&prog) {
                    let dom = self.vm.domain_of(exec_id);
                    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                    unsafe { run_native_bytes(&bytes, &mut self.vm.rt, dom); }
                    let _ = dom;
                    self.vm.mark_done(exec_id);
                }
            }
        }
        self.vm.run().map_err(|e| format!("{:?}", e))
    }

    /// Host a language program as a domain, lowering it to the CANONICAL SSA IR and running
    /// it on the SSA interpreter into this EarthVm's shared Nodule (so output/introspection
    /// work like every other domain). This is the SSA-native hosting path (乙): the language
    /// is compiled through the one unified pipeline, not the legacy stack VM.
    pub fn submit_ssa(&mut self, lang: &str, name: &str, source: &str) -> Result<usize, String> {
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        let lowering = lower_ssa_for(lang, source).ok_or_else(|| format!("no SSA lowering for `{}`", lang))?;
        let prog = lowering?;
        let dom = self.vm.rt.spawn(name, policy);
        crate::ssa::Interp::run_program_into(&prog, &mut self.vm.rt, dom).map_err(|e| format!("ssa: {}", e))?;
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native: true, native_bytes: 0, dom, elf: alloc::vec::Vec::new() });
        Ok(dom)
    }

    /// Host several language programs as concurrent domains over ONE shared Nodule, lowering
    /// each to SSA and running the SSA multi-domain scheduler (cross-domain send/recv). This
    /// is the SSA-native replacement for the old stack-VM `--earthvm-demo` messaging path.
    pub fn submit_domains(&mut self, jobs: &[(&str, &str, &str)]) -> Result<Vec<usize>, String> {
        let mut progs = alloc::vec::Vec::new();
        let mut doms = alloc::vec::Vec::new();
        for (lang, name, src) in jobs {
            let policy = *self.policies.get(*lang).unwrap_or(&GcPolicy::MarkSweep);
            let lowering = lower_ssa_for(lang, src).ok_or_else(|| format!("no SSA lowering for `{}`", lang))?;
            let prog = lowering?;
            let dom = self.vm.rt.spawn(name, policy);
            progs.push(prog);
            doms.push(dom);
        }
        crate::ssa::Interp::run_domains(&progs, &mut self.vm.rt, &doms).map_err(|e| format!("ssa: {}", e))?;
        for (i, d) in doms.iter().enumerate() {
            self.jobs.push(Job { language: jobs[i].0.to_string(), name: jobs[i].1.to_string(), native: true, native_bytes: 0, dom: *d, elf: alloc::vec::Vec::new() });
        }
        Ok(doms)
    }

    /// Submit a pre-compiled multi-function Program to run as a domain (used for
    /// programs with user functions / recursion, beyond the single-func Frontend ABI).
    pub fn submit_program(&mut self, lang: &str, name: &str, prog: crate::ir::Program) -> usize {
        let policy = *self.policies.get(lang).unwrap_or(&GcPolicy::MarkSweep);
        let native = prog.funcs.iter().all(|f| crate::jit::is_jittable_services(&f.code));
        let bytes = if native { prog.funcs.first().and_then(|f| crate::jit::compile_services(&f.code).ok()).map(|b| b.len()).unwrap_or(0) } else { 0 };
        let id = self.vm.spawn_program(name, policy, prog);
        self.jobs.push(Job { language: lang.to_string(), name: name.to_string(), native, native_bytes: bytes, dom: id, elf: alloc::vec::Vec::new() });
        id
    }
}

/// Execute JIT-compiled native code (entry signature `extern "C" fn(ctx, svc, dom, a0,a1,a2)`)
/// against `nod`'s services. Linux x86_64 only (mmap PROT_RWX + syscall).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe fn run_native_bytes(bytes: &[u8], nod: &mut crate::nodule::Nodule, dom: usize) {
    use crate::nodule::Services;
    let svc = Services::new(nod as *mut crate::nodule::Nodule);
    let len = bytes.len();
    let ret: isize;
    core::arch::asm!("syscall", in("rax") 9usize, in("rdi") 0usize, in("rsi") len,
        in("rdx") 7usize, in("r10") 0x22usize, in("r8") (-1i64), in("r9") 0usize, lateout("rax") ret);
    let p = ret as usize;
    if p == 0 { return; }
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), p as *mut u8, len);
    let f: extern "C" fn(usize, usize, usize, i64, i64, i64) -> i64 = core::mem::transmute(p);
    f(svc.ctx, &svc as *const Services as usize, dom, 0, 0, 0);
}

/// The default registry: the three frontends we ship, each with a distinct default GC
/// policy — demonstrating "one VM, many languages, per-language policy".
/// Lower `lang` source to the canonical SSA IR (the unified pipeline). Returns None for
/// languages that have no SSA lowering (currently only the script VM, Opal).
pub fn lower_ssa_for(lang: &str, src: &str) -> Option<Result<crate::ssa::Program, String>> {
    let r = match lang {
        "basalt" => crate::basalt::to_ir_program(src).and_then(|st| crate::stack_to_ssa::convert(&st)),
        "golike" => crate::ir::compile_golike_with_std(src).and_then(|st| crate::stack_to_ssa::convert(&st)),
        "kotlinlike" => crate::ir::compile_kotlinlike_with_std(src).and_then(|st| crate::stack_to_ssa::convert(&st)),
        "dartlike" => crate::ir::compile_dartlike_with_std(src).and_then(|st| crate::stack_to_ssa::convert(&st)),
        "flint" => crate::flint_ssa::lower_ssa(src),
        "jade" => crate::jade::lower_ssa(src),
        "quartz" => crate::quartz::lower_ssa(src),
        "amber" => crate::amber::lower_ssa(src),
        "graphite" => crate::graphite::lower_ssa(src),
        "mica" => crate::mica::lower_ssa(src),
        "spinel" => crate::spinel::lower_ssa(src),
        "obsidian" => crate::obsidian::lower_ssa(src),
        "onyx" => crate::onyx::lower_ssa(src),
        "slate" => crate::slate::lower_ssa(src),
        "fluorite" => crate::fluorite::lower_ssa(src),
        "tourmaline" => crate::tourmaline::lower_ssa(src),
        "diamond" => crate::diamond::lower_ssa(src),
        _ => return None,
    };
    Some(r)
}

pub fn default_earthvm(max_steps: u64) -> EarthVm {
    let mut g = EarthVm::new(max_steps);
    // The go-like language is Basalt (one frontend, not a duplicate): `basalt` lowers to
    // the shared IR on the JIT tier and also has the AOT-to-ELF path (`Mode::Aot`).
    g.register("basalt", compile_basalt_ir, GcPolicy::MarkSweep);
    g.register("golike", compile_golike_with_std, GcPolicy::MarkSweep);
    g.register("kotlinlike", compile_kotlinlike_with_std, GcPolicy::RefcountCycle);
    g.register("dartlike", compile_dartlike_with_std, GcPolicy::Generational);
    // The 15-language family (first batch: flint/basalt/opal; second batch: 12 new).
    // Each has its own surface (src/dialects.rs) that lowers to the shared IR, and its
    // own default GC policy per the design table.
    use crate::dialects::make_frontend;
    g.register("flint", make_frontend("flint"), GcPolicy::MarkSweep);
    g.register("jade", make_frontend("jade"), GcPolicy::MarkSweep);
    g.register("quartz", make_frontend("quartz"), GcPolicy::RefcountCycle);
    g.register("amber", make_frontend("amber"), GcPolicy::Generational);
    g.register("graphite", make_frontend("graphite"), GcPolicy::MarkSweep);
    g.register("mica", make_frontend("mica"), GcPolicy::MarkSweep);
    g.register("spinel", make_frontend("spinel"), GcPolicy::MarkSweep);
    g.register("obsidian", make_frontend("obsidian"), GcPolicy::MarkSweep);
    g.register("onyx", make_frontend("onyx"), GcPolicy::MarkSweep);
    g.register("slate", make_frontend("slate"), GcPolicy::MarkSweep);
    g.register("fluorite", make_frontend("fluorite"), GcPolicy::MarkSweep);
    g.register("tourmaline", make_frontend("tourmaline"), GcPolicy::MarkSweep);
    g.register("diamond", make_frontend("diamond"), GcPolicy::MarkSweep);
    // Self-contained language PLUGINS (src/plugin.rs): they carry their own parser/checker/
    // lowering/runtime — the core registers them through the Language trait, no per-language
    // knowledge here.
    g.register_plugin(crate::jade::plugin());
    g.register_plugin(crate::graphite::plugin());
    g.register_plugin(crate::quartz::plugin());
    g.register_plugin(crate::diamond::plugin());
    g.register_plugin(crate::amber::plugin());
    g.register_plugin(crate::fluorite::plugin());
    g.register_plugin(crate::onyx::plugin());
    g.register_plugin(crate::slate::plugin());
    g.register_plugin(crate::mica::plugin());
    g.register_plugin(crate::spinel::plugin());
    g.register_plugin(crate::obsidian::plugin());
    g.register_plugin(crate::tourmaline::plugin());
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn hosts_multiple_languages() {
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
        // Basalt is the go-like language and lowers to the shared IR: a multi-function
        // Basalt program runs on the same EarthVm JIT/interpreter as every other language.
        let mut g = default_earthvm(1_000_000);
        let id = g.submit("basalt", "bs", "func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }").unwrap();
        g.run().unwrap();
        assert_eq!(g.vm.output(id), vec!["58".to_string()]);
    }

    #[test]
    fn hosts_multifunc_program() {
        let mut g = default_earthvm(1_000_000);
        let prog = crate::ir::compile_golike_program("func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }").unwrap();
        let id = g.submit_program("golike", "p", prog);
        g.run().unwrap();
        assert_eq!(g.vm.output(id), vec!["58".to_string()]);
    }

    #[test]
    fn unknown_language_rejected() {
        let mut g = default_earthvm(1000);
        assert!(g.submit("cobol", "x", "print(1)").is_err());
    }

    #[test]
    fn jit_tier_reported() {
        // EarthVm reports whether a submitted program can go native (whole-program JIT).
        // A printed program is native now — Print is a runtime service call — so it IS
        // jittable; the job records native=true and a nonzero native size.
        let mut g = default_earthvm(1000);
        g.submit("golike", "printed", "print(1 + 2)").unwrap();
        assert!(g.jobs[0].native, "printed program is whole-jittable via the service path");
        assert!(g.jobs[0].native_bytes > 0);
        // a pure numeric IR is also jittable by the single-func service JIT
        let numeric = alloc::vec![Instr::PushInt(2), Instr::PushInt(3), Instr::Mul, Instr::Halt];
        assert!(crate::jit::is_jittable(&numeric));
    }

    #[test]
    fn cross_language_service_messaging() {
        // Two languages hosted by the SAME EarthVm, passing a message domain->domain.
        let mut g = default_earthvm(1_000_000);
        let recv_id = g.submit("golike", "recv_side", "recv got\nprint(got + 1)").unwrap();
        g.submit("kotlinlike", "send_side", "send 41 to 0\nprintln(0)").unwrap();
        g.run().unwrap();
        assert_eq!(g.vm.output(recv_id), vec!["42".to_string()]);
    }

    #[test]
    fn opal_runs_on_shared_runtime() {
        // Opal executes as a domain on EarthVm's shared Nodule: its lists live on that
        // domain's managed heap alongside EarthVm's compiled languages.
        let mut g = default_earthvm(5_000_000);
        let d = g.submit_opal("py", "let xs = [1, 2, 3]\nprint(len(xs))").unwrap();
        assert_eq!(g.output(d), vec!["3".to_string()]);
        assert!(g.live_objects(d) >= 1, "Opal list lives on the shared domain heap");
    }

    #[test]
    fn three_languages_one_runtime() {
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
        assert_eq!(g.vm.rt.count(), 3);
        assert_eq!(g.vm.rt.policy(gd), Some(GcPolicy::MarkSweep));
        assert_eq!(g.vm.rt.policy(od), Some(GcPolicy::RefcountCycle));
    }

    #[test]
    fn per_language_gc_policy() {
        let mut g = default_earthvm(1000);
        g.submit("golike", "g", "print(1)").unwrap();
        g.submit("kotlinlike", "k", "println(2)").unwrap();
        g.submit("dartlike", "d", "write(3)").unwrap();
        // each domain got its language's default policy
        assert_eq!(g.vm.policy(0), Some(GcPolicy::MarkSweep));
        assert_eq!(g.vm.policy(1), Some(GcPolicy::RefcountCycle));
        assert_eq!(g.vm.policy(2), Some(GcPolicy::Generational));
    }

    #[test]
    fn mode_jit_runs_native() {
        // Mode::Jit: a whole-jittable program runs as native code (Linux), producing the
        // same output as the interpreter would.
        let mut g = default_earthvm(1_000_000);
        g.set_mode(Mode::Jit);
        let id = g.submit("golike", "n", "print(6 * 7)").unwrap();
        assert!(g.jobs.last().unwrap().native, "print(6*7) is whole-jittable");
        assert!(g.jobs.last().unwrap().native_bytes > 0);
        g.run().unwrap();
        assert_eq!(g.output(id), vec!["42".to_string()], "JIT native code ran, output captured");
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
