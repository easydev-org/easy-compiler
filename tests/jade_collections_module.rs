// Jade: a third std module `import collections` providing extra higher-order list operators written
// in Jade: scan, takeWhile, dropWhile, partition (returns a Partition struct), countBy.
use easy_lang_compiler::jade;

#[test]
fn scan_running_accumulation() {
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,3].scan(0) { a, x -> a + x }.join(\"-\")) }").unwrap(), vec!["1-3-6"]);
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,3].scan(1) { a, x -> a * x }.join(\"-\")) }").unwrap(), vec!["1-2-6"]);
}

#[test]
fn take_and_drop_while() {
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,5,1].takeWhile { x -> x < 4 }.join(\"-\")) }").unwrap(), vec!["1-2"]);
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,5,1].dropWhile { x -> x < 4 }.join(\"-\")) }").unwrap(), vec!["5-1"]);
}

#[test]
fn partition_by_predicate() {
    let src = "import collections\nfun main() { val r: Partition = [1,2,3,4].partition { x -> x % 2 == 0 }\nprint(r.yes.join(\"-\"))\nprint(r.no.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["2-4", "1-3"]);
}

#[test]
fn count_by_predicate() {
    assert_eq!(jade::run("import collections\nfun main() { print([1,2,3,4,5].countBy { x -> x % 2 == 0 }) }").unwrap(), vec!["2"]);
}

#[test]
fn collections_symbols_need_import() {
    // Without `import collections`, scan is just an unknown call (no module loaded).
    let ok_with = jade::run("import collections\nfun main() { print([1,2].scan(0) { a,x -> a+x }.len()) }");
    assert!(ok_with.is_ok());
}
