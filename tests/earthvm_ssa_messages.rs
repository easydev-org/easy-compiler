// 乙 step 2: cross-domain messaging on the SSA scheduler (no stack VM).
// kotlinlike `send 41 to 0` -> golike `recv got; print(got+1)` = 42.
use easy_lang_compiler::earthvm::default_earthvm;

#[test]
fn ssa_cross_domain_send_recv() {
    easy_lang_compiler::plugin::set_legacy_langs(true);
    let mut g = default_earthvm(1_000_000);
    // domain 0: golike receiver ; domain 1: kotlinlike sender
    let doms = g.submit_domains(&[
        ("golike", "recv_side", "recv got\nprint(got + 1)"),
        ("kotlinlike", "send_side", "send 41 to 0\nprintln(100 - 1)"),
    ]).expect("submit_domains");
    assert_eq!(g.output(doms[0]), vec!["42".to_string()], "golike received 41 and printed 42");
    assert_eq!(g.output(doms[1]), vec!["99".to_string()], "kotlinlike printed 99");
}
