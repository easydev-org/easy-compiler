// Jade: single-argument lambdas `{ x -> expr }` as first-class values, callable via f(arg),
// capturing outer `val`s by value. (Kotlin-style closures; CallInd is 1-arg.)
use easy_lang_compiler::jade;

#[test]
fn lambda_literal_and_call() {
    assert_eq!(jade::run("fun main() { val f = { x -> x * 2 }\nprint(f(5)) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { val add = { x -> x + 10 }\nprint(add(32)) }").unwrap(), vec!["42"]);
}

#[test]
fn lambda_captures_outer_vals() {
    assert_eq!(jade::run("fun main() { val base = 100\nval f = { x -> x + base }\nprint(f(23)) }").unwrap(), vec!["123"]);
    assert_eq!(jade::run("fun main() { val a = 10\nval b = 20\nval f = { x -> x + a + b }\nprint(f(12)) }").unwrap(), vec!["42"]);
}

#[test]
fn lambda_used_in_loop() {
    let src = "fun main() { val dbl = { x -> x * 2 }\nvar s = 0\nfor i in 1..4 { s = s + dbl(i) }\nprint(s) }";
    // dbl(1)+dbl(2)+dbl(3)+dbl(4) = 2+4+6+8 = 20
    assert_eq!(jade::run(src).unwrap(), vec!["20"]);
}
