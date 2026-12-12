// Core-language multi-domain concurrency + per-domain GC policy/stats on EarthVM — the runtime
// advantage: several core languages run as isolated domains on ONE shared Nodule, each with its own
// GC policy, message-passing between them, and observable per-domain heap stats.
use easy_lang_compiler::earthvm::default_earthvm;
use easy_lang_compiler::managed::GcPolicy;

#[test]
fn three_core_languages_concurrent_distinct_output() {
    let mut g = default_earthvm(2_000_000);
    let ds = g.submit_domains(&[
        ("flint", "faleth", "fn main() -> i64 { print(11); return 0; }"),
        ("jade", "kael", "fun main() { print(22) }"),
        ("basalt", "gorn", "func main() { print(33) }"),
    ]).expect("three core domains");
    assert_eq!(g.output(ds[0]), vec!["11".to_string()]);
    assert_eq!(g.output(ds[1]), vec!["22".to_string()]);
    assert_eq!(g.output(ds[2]), vec!["33".to_string()]);
    // isolated heaps: nothing leaked after each domain finished
    for d in &ds { assert_eq!(g.live_objects(*d), 0, "domain {} leaked objects", d); }
}

#[test]
fn per_domain_gc_policy_is_per_language() {
    let mut g = default_earthvm(5_000_000);
    let ds = g.submit_domains(&[
        ("jade", "kael", "fun main() { print(1) }"),
        ("quartz", "sylth", "func main() { print(2); }"),
        ("basalt", "gorn", "func main() { print(3) }"),
    ]).expect("mixed-policy domains");
    // Each language's declared policy is applied to its own domain — one runtime, many memory models.
    assert_eq!(g.rt.policy(ds[0]), Some(GcPolicy::MarkSweep));      // Kael
    assert_eq!(g.rt.policy(ds[1]), Some(GcPolicy::RefcountCycle));  // Sylth (ARC)
    assert_eq!(g.rt.policy(ds[2]), Some(GcPolicy::MarkSweep));      // Gorn
}

#[test]
fn concurrency_with_cross_domain_messages_and_stats() {
    // Two domains run concurrently and exchange a message; per-domain GC stats are observable.
    let mut g = default_earthvm(2_000_000);
    let ds = g.submit_domains(&[
        ("flint", "rx", "fn main() -> i64 { let got: i64 = recv(); print(got + 1); return 0; }"),
        ("jade", "tx", "fun main() { val r = send(0, 41)\nprint(99) }"),
    ]).expect("messaging domains");
    assert_eq!(g.output(ds[0]), vec!["42".to_string()]);
    assert_eq!(g.output(ds[1]), vec!["99".to_string()]);
    // per-domain stats are queryable for each core-language domain
    let stats = g.rt.all_stats();
    assert!(stats.len() >= 2, "stats for each domain: {:?}", stats.len());
    for (_name, st) in &stats {
        // the stats line carries a policy name and counters (observable, not blank)
        assert!(st.line().contains("policy="), "gc stat line: {}", st.line());
    }
}
