// Jade is Kotlin/Swift-lineage: `val` = immutable binding, `var` = mutable binding (a real
// distinction), plus ordinary imperative control flow (if/while). One form per construct:
// `fun` (not `fn`); assignment only to `var`; null-safety (T?) + Result/? for errors.
use easy_lang_compiler::jade;

#[test]
fn val_is_immutable_var_is_mutable() {
    // reassigning a val is a type error
    assert!(jade::lower_ssa("fun main() { val x: i64 = 1\nx = 2\nprint(x) }").is_err(), "val is immutable");
    // reassigning a var is allowed
    let ok = "fun main() { var x: i64 = 1\nx = 2\nprint(x) }";
    assert_eq!(jade::run(ok).unwrap(), vec!["2"]);
}

#[test]
fn while_loop_is_supported() {
    // sum 1..=5 with a var + while
    let src = "fun main() { var s: i64 = 0\nvar i: i64 = 1\nwhile i <= 5 { s = s + i\ni = i + 1 }\nprint(s) }";
    assert_eq!(jade::run(src).unwrap(), vec!["15"]);
}

#[test]
fn null_safety_and_result() {
    assert_eq!(jade::run("fun main() { val x: i64 = 42\nprint(x) }").unwrap(), vec!["42"]);
    let ok = "fun parse(s: i64) -> Result<i64, str> { if s < 0 { return Err(\"neg\") }\nreturn Ok(s) }\nfun run2(s: i64) -> Result<i64, str> { val v: i64 = parse(s)?\nreturn Ok(v + 1) }\nfun main() { print(run2(41)) }";
    assert_eq!(jade::run(ok).unwrap(), vec!["Ok(42)"]);
}
