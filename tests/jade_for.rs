// Jade: `for x in list { ... }` — iterate a list's elements in order (a common, idiomatic
// loop; no deprecated/alternate forms).
use easy_lang_compiler::jade;

#[test]
fn for_in_accumulates() {
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor x in [1,2,3,4] { s = s + x }\nprint(s) }").unwrap(), vec!["10"]);
}

#[test]
fn for_in_prints_each() {
    assert_eq!(jade::run("fun main() { for x in [10, 20, 30] { print(x) } }").unwrap(), vec!["10", "20", "30"]);
}

#[test]
fn for_in_over_structs_and_empty() {
    assert_eq!(jade::run("struct P { v: i64 }\nfun main() { var s: i64 = 0\nfor p in [P { v: 1 }, P { v: 2 }] { s = s + p.v }\nprint(s) }").unwrap(), vec!["3"]);
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor x in [] { s = s + x }\nprint(s) }").unwrap(), vec!["0"]);
}

#[test]
fn for_in_requires_list() {
    assert!(jade::lower_ssa("fun main() { for x in 5 { print(x) } }").is_err());
}
