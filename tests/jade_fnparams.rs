// Jade: function-typed parameters `f: (T) -> U` let the JS-source std prelude express generic
// higher-order helpers (sumBy / anyMatch) written directly in Jade, calling the lambda as f(x).
use easy_lang_compiler::jade;

#[test]
fn function_typed_param_applied() {
    // a user function taking a function-typed parameter
    let src = "fun apply(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { val inc = { n -> n + 1 }\nprint(apply(inc, 41)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["42"]);
    // inline lambda argument
    assert_eq!(jade::run("fun apply(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { print(apply({ n -> n * 2 }, 21)) }").unwrap(), vec!["42"]);
}

#[test]
fn prelude_sum_by() {
    assert_eq!(jade::run("fun main() { print([1,2,3].sumBy { x -> x * 10 }) }").unwrap(), vec!["60"]);
}

#[test]
fn prelude_any_match() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].anyMatch { x -> x > 3 }) }").unwrap(), vec!["true"]);
    assert_eq!(jade::run("fun main() { print([1,2].anyMatch { x -> x > 5 }) }").unwrap(), vec!["false"]);
}

#[test]
fn prelude_has() {
    assert_eq!(jade::run("fun main() { print([1,2,3].has(2))\nprint([1,2,3].has(9)) }").unwrap(), vec!["true", "false"]);
}
