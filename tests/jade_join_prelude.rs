// Jade: `join(sep)` for [i64] is now implemented in the std PRELUDE as Jade source
// (loop + toString + str concat), not a VM builtin.
use easy_lang_compiler::jade;

#[test]
fn join_basic() {
    assert_eq!(jade::run("fun main() { print([1,2,3].join(\"-\")) }").unwrap(), vec!["1-2-3"]);
    assert_eq!(jade::run("fun main() { print([10,20,30,40].join(\",\")) }").unwrap(), vec!["10,20,30,40"]);
}

#[test]
fn join_single_and_empty() {
    assert_eq!(jade::run("fun main() { print([7].join(\"-\")) }").unwrap(), vec!["7"]);
    assert_eq!(jade::run("fun main() { val e: [i64] = []\nprint(\"[\" + e.join(\"-\") + \"]\") }").unwrap(), vec!["[]"]);
}

#[test]
fn join_after_transformation() {
    // chained: filter/map then prelude join
    assert_eq!(jade::run("fun main() { print([1,2,3,4].filter { x -> x % 2 == 0 }.map { x -> x * 10 }.join(\"+\")) }").unwrap(), vec!["20+40"]);
}

#[test]
fn join_sep_must_be_str() {
    assert!(jade::check("fun main() { print([1,2].join(5)) }").is_err());
}
