// Jade: `sorted()` for [i64] migrated to the Jade std prelude (insertion sort in Jade), and list
// `+` now yields a fresh, MUTABLE list (so a sorted() copy doesn't mutate the source).
use easy_lang_compiler::jade;

#[test]
fn sorted_via_prelude() {
    assert_eq!(jade::run("fun main() { print([3,1,2].sorted().join(\"-\")) }").unwrap(), vec!["1-2-3"]);
    assert_eq!(jade::run("fun main() { print([5,4,3,2,1].sorted().join(\"-\")) }").unwrap(), vec!["1-2-3-4-5"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].sorted().join(\"-\")) }").unwrap(), vec!["1-2-3"]);
}

#[test]
fn sorted_does_not_mutate_source() {
    assert_eq!(jade::run("fun main() { val a = [3,1,2]\nval s = a.sorted()\nprint(a.join(\"-\"))\nprint(s.join(\"-\")) }").unwrap(), vec!["3-1-2", "1-2-3"]);
}

#[test]
fn sorted_empty_and_single() {
    assert_eq!(jade::run("fun main() { print([].sorted().len()) }").unwrap(), vec!["0"]);
    assert_eq!(jade::run("fun main() { print([5].sorted().join(\"-\")) }").unwrap(), vec!["5"]);
}

#[test]
fn list_concat_is_a_fresh_mutable_list() {
    // mutating a concat result must not touch the original, and must stick
    assert_eq!(jade::run("fun main() { var r = [] + [1,2,3]\nr[0] = 99\nprint(r.join(\"-\")) }").unwrap(), vec!["99-2-3"]);
    assert_eq!(jade::run("fun main() { val a = [3,1,2]\nvar r = [] + a\nr[0] = 99\nprint(a.join(\"-\"))\nprint(r.join(\"-\")) }").unwrap(), vec!["3-1-2", "99-1-2"]);
}
