// Jade: list methods sum / sorted / reversed / contains / join / len.
use easy_lang_compiler::jade;

#[test]
fn list_aggregates() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].sum()) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].len()) }").unwrap(), vec!["3"]);
}

#[test]
fn list_sorted_reversed() {
    assert_eq!(jade::run("fun main() { val s = [3,1,2].sorted()\nprint(s[0])\nprint(s[2]) }").unwrap(), vec!["1", "3"]);
    assert_eq!(jade::run("fun main() { val r = [1,2,3].reversed()\nprint(r[0])\nprint(r[2]) }").unwrap(), vec!["3", "1"]);
}

#[test]
fn list_contains_join() {
    assert_eq!(jade::run("fun main() { print([1,2,3].contains(2))\nprint([1,2,3].contains(9)) }").unwrap(), vec!["true", "false"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].join(\"-\")) }").unwrap(), vec!["1-2-3"]);
}

#[test]
fn list_method_type_checks() {
    assert!(jade::lower_ssa("fun main() { print([true].sum()) }").is_err(), "sum needs [i64]");
    assert!(jade::lower_ssa("fun main() { print([1,2].join(5)) }").is_err(), "join needs str sep");
}
