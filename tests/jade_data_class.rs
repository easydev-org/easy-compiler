// Jade: data class -- `data class Point(x: i64, y: i64)` auto-derives structural equality,
// a Kotlin-style toString() ("Point(x=1, y=2)"), and copy(...) (full/empty/named/partial).
use easy_lang_compiler::jade;

#[test]
fn positional_construction_and_fields() {
    assert_eq!(jade::run("data class Point(x: i64, y: i64)\nfun main() { val p = Point(3, 4)\nprint(p.x + p.y) }").unwrap(), vec!["7"]);
}

#[test]
fn toString_is_kotlin_style() {
    assert_eq!(jade::run("data class Point(x: i64, y: i64)\nfun main() { print(Point(1, 2).toString()) }").unwrap(), vec!["Point(x=1, y=2)"]);
}

#[test]
fn structural_equality() {
    assert_eq!(jade::run("data class Point(x: i64, y: i64)\nfun main() { print(Point(1,2) == Point(1,2))\nprint(Point(1,2) == Point(3,4)) }").unwrap(), vec!["true", "false"]);
}

#[test]
fn copy_full_empty_and_named() {
    // full positional copy
    assert_eq!(jade::run("data class P(x: i64, y: i64)\nfun main() { print(P(1,2).copy(3,4).toString()) }").unwrap(), vec!["P(x=3, y=4)"]);
    // empty copy equals the original
    assert_eq!(jade::run("data class P(x: i64, y: i64)\nfun main() { val p = P(1,2)\nprint(p.copy() == p) }").unwrap(), vec!["true"]);
    // named partial copy: only x changes
    assert_eq!(jade::run("data class P(x: i64, y: i64)\nfun main() { print(P(1,2).copy(x = 9).toString()) }").unwrap(), vec!["P(x=9, y=2)"]);
    // named copy changing both
    assert_eq!(jade::run("data class P(x: i64, y: i64)\nfun main() { print(P(1,2).copy(x = 9, y = 8).toString()) }").unwrap(), vec!["P(x=9, y=8)"]);
}

#[test]
fn data_class_with_custom_method() {
    let src = "data class Point(x: i64, y: i64) {\nfun sum() -> i64 { return self.x + self.y } }\nfun main() { print(Point(3,4).sum()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7"]);
}

#[test]
fn copy_with_wrong_arity_is_error() {
    let src = "data class Point(x: i64, y: i64)\nfun main() { print(Point(1).x) }";
    assert!(jade::check(src).is_err(), "wrong constructor arity rejected");
}
