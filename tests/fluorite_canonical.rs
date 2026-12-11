// Fluorite enforces ONE canonical form per construct (focused language, not a C++-style
// multi-way language): `fn` not `fun`, `let` not `val`/`var`.
use easy_lang_compiler::fluorite;

#[test]
fn rejects_non_canonical_keywords() {
    assert!(fluorite::lower_ssa("fun main() { print(1) }").is_err(), "`fun` rejected; use `fn`");
    assert!(fluorite::lower_ssa("fn main() { val x = 1; print(x) }").is_err(), "`val` rejected; use `let`");
    assert!(fluorite::lower_ssa("fn main() { var x = 1; print(x) }").is_err(), "`var` rejected; use `let`");
}

#[test]
fn accepts_canonical_form() {
    assert_eq!(fluorite::run("fn main() { let x = 42; print(x) }").unwrap(), vec!["42"]);
}
