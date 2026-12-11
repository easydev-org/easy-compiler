// Jade: destructuring declarations -- `val (a, b) = ...` desugars into a temp plus component
// reads. Pairs read .first/.second; structs/data classes read fields by declaration order.
use easy_lang_compiler::jade;

#[test]
fn pair_destructuring() {
    assert_eq!(jade::run("fun main() { val (a, b) = [1,2].zip([10,20])[0]\nprint(a)\nprint(b) }").unwrap(), vec!["1", "10"]);
}

#[test]
fn data_class_destructuring() {
    assert_eq!(jade::run("data class P(x: i64, y: i64)\nfun main() { val (px, py) = P(3, 4)\nprint(px)\nprint(py) }").unwrap(), vec!["3", "4"]);
}

#[test]
fn struct_destructuring() {
    assert_eq!(jade::run("struct P { x: i64, y: i64 }\nfun main() { val (a, b) = P { x: 5, y: 6 }\nprint(a)\nprint(b) }").unwrap(), vec!["5", "6"]);
}

#[test]
fn destructured_values_usable_in_expressions() {
    let src = "data class P(x: i64, y: i64)\nfun main() { val (a, b) = P(3, 4)\nprint(a + b)\nprint(max(a, b)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7", "4"]);
}

#[test]
fn destructuring_in_loop_body() {
    let src = "fun main() { for z in [1,2].zip([10,20]) { val (a, b) = z\nprint(a + b) } }";
    assert_eq!(jade::run(src).unwrap(), vec!["11", "22"]);
}
