// Cross-language concurrency on ONE shared EarthVM runtime: core-language programs run as domains on
// the same Nodule and message each other (`send(to, v)` / `recv()`), each with its own GC policy.
// This is the "EarthVM advantage" from docs/language-comparison.md §6.2 — not a per-language runtime.
use easy_lang_compiler::earthvm::default_earthvm;

#[test]
fn kael_to_gorn_cross_domain() {
    // Gorn (Go-like) receiver domain 0 ; Kael (Kotlin-like) sender domain 1. One shared Nodule.
    let mut g = default_earthvm(2_000_000);
    let doms = g.submit_domains(&[
        ("basalt", "gorn_rx", "func main() { recv got\nprint(got + 1) }"),
        ("jade", "kael_tx", "fun main() { val r = send(0, 41)\nprint(99) }"),
    ]).expect("submit_domains (Gorn + Kael on one runtime)");
    assert_eq!(g.output(doms[0]), vec!["42".to_string()], "Gorn received 41 across the language boundary and printed 42");
    assert_eq!(g.output(doms[1]), vec!["99".to_string()], "Kael sender ran in its own domain");
}

#[test]
fn kael_to_kael_cross_domain() {
    let mut g = default_earthvm(2_000_000);
    let doms = g.submit_domains(&[
        ("jade", "rx", "fun main() { val got = recv()\nprint(got + 1) }"),
        ("jade", "tx", "fun main() { val r = send(0, 41)\nprint(99) }"),
    ]).expect("submit_domains (two Kael domains)");
    assert_eq!(g.output(doms[0]), vec!["42".to_string()]);
    assert_eq!(g.output(doms[1]), vec!["99".to_string()]);
}
