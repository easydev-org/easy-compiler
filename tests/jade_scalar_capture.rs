// Jade: scalar reference capture via boxing. A `var` scalar assigned inside a lambda is boxed into
// a 1-element list (cell-backed, captured by reference), so writes propagate to the outer variable:
// reads `c` -> `c[0]`, writes `c = e` -> `c[0] = e`.
use easy_lang_compiler::jade;

#[test]
fn also_writes_outer_scalar() {
    let src = "fun main() { var c = 0\nval r = 10.also { x -> c = x }\nprint(r)\nprint(c) }";
    assert_eq!(jade::run(src).unwrap(), vec!["10", "10"]);
}

#[test]
fn lambda_accumulates_into_outer_scalar() {
    let src = "fun main() { var sum = 0\nval xs = [1,2,3]\nxs.forEach { x -> sum = sum + x }\nprint(sum) }";
    assert_eq!(jade::run(src).unwrap(), vec!["6"]);
}

#[test]
fn counter_in_lambda() {
    let src = "fun main() { var n = 0\nval xs = [1,2,3,4]\nxs.forEach { _ -> n = n + 1 }\nprint(n) }";
    assert_eq!(jade::run(src).unwrap(), vec!["4"]);
}

#[test]
fn let_mutates_outer_scalar() {
    let src = "fun main() { var c = 5\nval r = 1.let { x -> c = c + x\nc }\nprint(r) }";
    assert_eq!(jade::run(src).unwrap(), vec!["6"]);
}
