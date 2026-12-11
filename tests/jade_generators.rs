// Jade: a minimal coroutine/generator prototype. A function containing `yield(e)` is a generator
// (is_gen); calling it drives the SSA task via GenNew/GenStep/Yield and collects the yielded values
// into a list ([i64]). This exercises the interpreter's existing task/yield infrastructure.
use easy_lang_compiler::jade;

#[test]
fn generator_basic() {
    let src = "fun counter(n: i64) -> i64 { var i = 0\nwhile i < n { yield(i)\ni = i + 1 }\nreturn 0 }\nfun main() { val xs = counter(3)\nprint(xs.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["0-1-2"]);
}

#[test]
fn generator_with_condition() {
    let src = "fun evens(n: i64) -> i64 { var i = 0\nwhile i < n { if i % 2 == 0 { yield(i) }\ni = i + 1 }\nreturn 0 }\nfun main() { val xs = evens(6)\nprint(xs.len())\nprint(xs.join(\",\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3", "0,2,4"]);
}

#[test]
fn generator_result_is_a_list() {
    let src = "fun counter(n: i64) -> i64 { var i = 0\nwhile i < n { yield(i)\ni = i + 1 }\nreturn 0 }\nfun main() { print(counter(4).map { x -> x * 2 }.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["0-2-4-6"]);
}

#[test]
fn empty_generator() {
    let src = "fun none() -> i64 { return 0 }\nfun main() { val xs = none()\nprint(xs.len()) }";
    // a non-generator returning 0: `none()` is i64, not a list — but len on it is a type error
    // (kept here as a documentation of the boundary). Use a generator that yields nothing instead.
    let gen = "fun none() -> i64 { var i = 0\nwhile i < 0 { yield(i)\ni = i + 1 }\nreturn 0 }\nfun main() { print(none().len()) }";
    assert!(jade::run(src).is_err());
    assert_eq!(jade::run(gen).unwrap(), vec!["0"]);
}
