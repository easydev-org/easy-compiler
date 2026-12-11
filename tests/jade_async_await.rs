// Jade: async/await task composition -- `async fun` declares a task function; `await f(args)`
// spawns it as a task (SSA SpawnTask) and runs it to completion (Await), yielding its result.
// Interpreter path (the task runtime lives there; AOT/wasm GenNew/Await remain stubs).
use easy_lang_compiler::jade;

#[test]
fn await_basic() {
    assert_eq!(jade::run("async fun compute(x: i64) -> i64 { return x * 2 }\nfun main() { print(await compute(21)) }").unwrap(), vec!["42"]);
}

#[test]
fn multiple_awaits() {
    let src = "async fun inc(x: i64) -> i64 { return x + 1 }\nasync fun dbl(x: i64) -> i64 { return x * 2 }\nfun main() { print(await dbl(10))\nprint(await inc(5)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["20", "6"]);
}

#[test]
fn await_in_expression() {
    assert_eq!(jade::run("async fun sq(x: i64) -> i64 { return x * x }\nfun main() { print(await sq(7) + 1) }").unwrap(), vec!["50"]);
    assert_eq!(jade::run("async fun sq(x: i64) -> i64 { return x * x }\nfun main() { print(await sq(3) + await sq(4)) }").unwrap(), vec!["25"]);
}

#[test]
fn await_with_body_logic() {
    let src = "async fun fact(n: i64) -> i64 { var r = 1\nvar i = 1\nwhile i <= n { r = r * i\ni = i + 1 }\nreturn r }\nfun main() { print(await fact(5)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["120"]);
}
