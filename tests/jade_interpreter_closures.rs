// Jade: the interpreter (the path used by `easyc --jade` and jade::run) fully supports closures,
// generators and coroutines. This pins that the public execution path never silently routes through
// the incomplete native AOT subset (which only covers scalar/record programs).
use easy_lang_compiler::jade;

#[test]
fn interpreter_closure_call() {
    assert_eq!(jade::run("fun main() { val f = { x -> x * 2 }\nprint(f(5)) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { val add = { a, b -> a + b }\nprint(add(3, 4)) }").unwrap(), vec!["7"]);
}

#[test]
fn interpreter_capturing_closure() {
    assert_eq!(jade::run("fun main() { val k = 10\nval f = { x -> x + k }\nprint(f(5)) }").unwrap(), vec!["15"]);
}

#[test]
fn interpreter_generator_and_async() {
    assert_eq!(jade::run("fun g(n: i64) -> i64 { var i = 0\nwhile i < n { yield(i)\ni = i + 1 }\nreturn 0 }\nfun main() { print(g(3).join(\"-\")) }").unwrap(), vec!["0-1-2"]);
    assert_eq!(jade::run("async fun sq(x: i64) -> i64 { return x * x }\nfun main() { print(await sq(7)) }").unwrap(), vec!["49"]);
}
