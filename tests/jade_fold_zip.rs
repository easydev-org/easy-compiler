// Jade: fold(init, f) with a 2-arg lambda (via a new CallInd2) and zip(other) producing pairs
// with `.first`/`.second` (via a new pair type).
use easy_lang_compiler::jade;

#[test]
fn fold_sum_product_max() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].fold(0) { acc, x -> acc + x }) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { print([1,2,3,4].fold(1) { acc, x -> acc * x }) }").unwrap(), vec!["24"]);
    assert_eq!(jade::run("fun main() { print([3,1,4,1,5].fold(0) { acc, x -> max(acc, x) }) }").unwrap(), vec!["5"]);
}

#[test]
fn fold_accumulates() {
    // count how many exceed 2 via fold
    let src = "fun main() { print([1,2,3,4,5].fold(0) { acc, x -> if x > 2 { acc + 1 } else { acc } }) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3"]);
}

#[test]
fn zip_pairs() {
    let src = "fun main() { val z = [1,2,3].zip([10,20,30])\nprint(z.len())\nprint(z[0].first)\nprint(z[0].second)\nprint(z[2].first + z[2].second) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3", "1", "10", "33"]);
}

#[test]
fn zip_clamps_to_shorter() {
    assert_eq!(jade::run("fun main() { print([1,2].zip([10,20,30]).len()) }").unwrap(), vec!["2"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].zip([10]).len()) }").unwrap(), vec!["1"]);
}

#[test]
fn fold_type_check() {
    // fold requires a 2-arg lambda
    assert!(jade::check("fun main() { print([1,2].fold(0) { x -> x }) }").is_err());
}
