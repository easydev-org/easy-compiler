// Jade enforces ONE canonical form and ONE philosophy (null-safety + Result):
//   * `fun` (not `fn`), `val` only (no `var`)
//   * `val` bindings are TRULY immutable: reassignment is a type error
//   * no `while` (loops need mutable state; use `if` + recursion)
use easy_lang_compiler::jade;

#[test]
fn rejects_var_binding() {
    assert!(jade::lower_ssa("fun main() { var x: i64 = 1\nprint(x) }").is_err(), "`var` rejected; use `val`");
}

#[test]
fn rejects_reassignment_of_val() {
    let src = "fun main() { val x: i64 = 1\nx = 2\nprint(x) }";
    assert!(jade::lower_ssa(src).is_err(), "val is immutable: reassignment must be rejected");
}

#[test]
fn rejects_while_loop() {
    let src = "fun f(n: i64) -> i64 {\nwhile n > 0 { }\nreturn 0 }\nfun main() { }";
    assert!(jade::lower_ssa(src).is_err(), "no `while`: use if + recursion");
}

#[test]
fn accepts_canonical_and_recursion() {
    assert_eq!(jade::run("fun main() { val x: i64 = 42\nprint(x) }").unwrap(), vec!["42"]);
    // recursion replaces loops
    let fact = "fun fact(n: i64) -> i64 { if n <= 1 { return 1 }\nreturn n * fact(n - 1) }\nfun main() { print(fact(5)) }";
    assert_eq!(jade::run(fact).unwrap(), vec!["120"]);
}
