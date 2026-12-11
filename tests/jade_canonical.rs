// Jade enforces ONE canonical form: `fun` (not `fn`), `val` only (no `var` — bindings are
// immutable). This is the "focused language" policy, like fluorite.
use easy_lang_compiler::jade;

#[test]
fn rejects_var_binding() {
    assert!(jade::lower_ssa("fun main() { var x: i64 = 1\nprint(x) }").is_err(), "`var` rejected; use `val`");
}

#[test]
fn accepts_canonical_val() {
    assert_eq!(jade::run("fun main() { val x: i64 = 42\nprint(x) }").unwrap(), vec!["42"]);
}
