// Jade: default parameters (`fun f(x: i64 = 0)`) + general named arguments at call sites.
// Defaults fill omitted params; named args may reorder and skip defaulted params.
use easy_lang_compiler::jade;

#[test]
fn default_trailing_param() {
    assert_eq!(jade::run("fun inc(x: i64, by: i64 = 1) -> i64 { return x + by }\nfun main() { print(inc(10))\nprint(inc(10, 5)) }").unwrap(), vec!["11", "15"]);
    assert_eq!(jade::run("fun greet(name: str, punct: str = \"!\") -> str { return name + punct }\nfun main() { print(greet(\"hi\"))\nprint(greet(\"hi\", \"?\")) }").unwrap(), vec!["hi!", "hi?"]);
}

#[test]
fn named_arguments_reorder() {
    assert_eq!(jade::run("fun sub(a: i64, b: i64) -> i64 { return a - b }\nfun main() { print(sub(b = 3, a = 10)) }").unwrap(), vec!["7"]);
    assert_eq!(jade::run("fun f(a: i64, b: i64, c: i64) -> i64 { return a*100 + b*10 + c }\nfun main() { print(f(c=1, a=2, b=3)) }").unwrap(), vec!["231"]);
}

#[test]
fn named_can_skip_defaulted_params() {
    // f(1) -> 6 (1+2+3); f(1, c=10) -> 13 (1+2+10)
    assert_eq!(jade::run("fun f(a: i64, b: i64 = 2, c: i64 = 3) -> i64 { return a + b + c }\nfun main() { print(f(1))\nprint(f(1, c = 10)) }").unwrap(), vec!["6", "13"]);
}

#[test]
fn multiple_defaults_and_arity() {
    assert_eq!(jade::run("fun f(a: i64 = 1, b: i64 = 2) -> i64 { return a + b }\nfun main() { print(f())\nprint(f(10))\nprint(f(10, 20)) }").unwrap(), vec!["3", "12", "30"]);
}

#[test]
fn missing_required_is_error() {
    let src = "fun f(a: i64, b: i64) -> i64 { return a + b }\nfun main() { print(f(1)) }";
    assert!(jade::check(src).is_err(), "missing required argument rejected");
}

#[test]
fn unknown_named_arg_is_error() {
    let src = "fun f(a: i64) -> i64 { return a }\nfun main() { print(f(z = 1)) }";
    assert!(jade::check(src).is_err(), "unknown named argument rejected");
}
