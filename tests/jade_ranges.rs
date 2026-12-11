// Jade: integer ranges in for-loops -- `a..b` (inclusive) and `a until b` (exclusive),
// Kotlin-style. Bounds must be i64; the loop var is i64.
use easy_lang_compiler::jade;

#[test]
fn inclusive_range() {
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor i in 1..5 { s = s + i }\nprint(s) }").unwrap(), vec!["15"]);
    assert_eq!(jade::run("fun main() { for i in 3..3 { print(i) } }").unwrap(), vec!["3"]);
    assert_eq!(jade::run("fun main() { var c: i64 = 0\nfor i in 5..1 { c = c + 1 }\nprint(c) }").unwrap(), vec!["0"]);
}

#[test]
fn until_range_exclusive() {
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor i in 0 until 5 { s = s + i }\nprint(s) }").unwrap(), vec!["10"]);
}

#[test]
fn break_continue_in_range() {
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor i in 1..10 { if i == 4 { break }\ns = s + i }\nprint(s) }").unwrap(), vec!["6"]);
    // 1+2+4+5 = 12
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor i in 1..5 { if i == 3 { continue }\ns = s + i }\nprint(s) }").unwrap(), vec!["12"]);
}

#[test]
fn non_integer_bounds_rejected() {
    assert!(jade::lower_ssa("fun main() { for i in 1..\"x\" { print(i) } }").is_err());
}
