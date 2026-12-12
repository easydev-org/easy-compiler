// Jade: more `import collections` higher-order algorithms written in Jade source --
// sumOf, sortedBy, minBy, maxBy, countIf -- extending the Kotlin-style collection surface.
use easy_lang_compiler::jade;

#[test]
fn sum_of() {
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,3].sumOf { x -> x * 2 }) }").unwrap(), vec!["12"]);
}

#[test]
fn sorted_by() {
    assert_eq!(jade::run("import collections\nfun main() { print([3,1,2].sortedBy { x -> x }.join(\"-\")) }").unwrap(), vec!["1-2-3"]);
    // sort descending by negating the key
    assert_eq!(jade::run("import collections\nfun main() { print([5,2,8].sortedBy { x -> 0 - x }.join(\",\")) }").unwrap(), vec!["8,5,2"]);
}

#[test]
fn min_by_max_by() {
    assert_eq!(jade::run("import collections\nfun main() { print([5,2,8,1].minBy { x -> x }) }").unwrap(), vec!["1"]);
    assert_eq!(jade::run("import collections\nfun main() { print([5,2,8,1].maxBy { x -> x }) }").unwrap(), vec!["8"]);
    // empty list -> 0
    assert_eq!(jade::run("import collections\nfun main() { print([].minBy { x -> x }) }").unwrap(), vec!["0"]);
}

#[test]
fn count_if() {
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,3,4,5].countIf { x -> x % 2 == 0 }) }").unwrap(), vec!["2"]);
}
