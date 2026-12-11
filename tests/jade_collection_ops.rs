// Jade: richer collection higher-order operators -- any/all (predicates), flatMap,
// distinct, indexOf, take, drop (reusing the lambda/CallInd pipeline).
use easy_lang_compiler::jade;

#[test]
fn any_and_all() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].any { x -> x > 3 }) }").unwrap(), vec!["true"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].any { x -> x > 9 }) }").unwrap(), vec!["false"]);
    assert_eq!(jade::run("fun main() { print([2,4,6].all { x -> x % 2 == 0 }) }").unwrap(), vec!["true"]);
    assert_eq!(jade::run("fun main() { print([2,3,4].all { x -> x % 2 == 0 }) }").unwrap(), vec!["false"]);
}

#[test]
fn flat_map() {
    let src = "fun main() { val xs = [1,2,3]\nval ys = xs.flatMap { x -> [x, x * 10] }\nprint(ys.len())\nprint(ys.join(\",\")) }";
    // [1,10,2,20,3,30]
    assert_eq!(jade::run(src).unwrap(), vec!["6", "1,10,2,20,3,30"]);
}

#[test]
fn distinct() {
    assert_eq!(jade::run("fun main() { val d = [1,2,2,3,1,3].distinct()\nprint(d.len())\nprint(d.join(\"-\")) }").unwrap(), vec!["3", "1-2-3"]);
}

#[test]
fn index_of() {
    assert_eq!(jade::run("fun main() { print([10,20,30].indexOf(20))\nprint([10,20,30].indexOf(99)) }").unwrap(), vec!["1", "-1"]);
}

#[test]
fn take_and_drop() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4,5].take(2).join(\"-\")) }").unwrap(), vec!["1-2"]);
    assert_eq!(jade::run("fun main() { print([1,2,3,4,5].drop(3).join(\"-\")) }").unwrap(), vec!["4-5"]);
    // take beyond length clamps
    assert_eq!(jade::run("fun main() { print([1,2].take(9).join(\"-\")) }").unwrap(), vec!["1-2"]);
}

#[test]
fn combined_pipeline() {
    // evens doubled, distinct, take 2
    let src = "fun main() { val xs = [1,2,2,3,4,4]\nval r = xs.filter { x -> x % 2 == 0 }.map { x -> x * 2 }.distinct().take(2)\nprint(r.join(\"-\")) }";
    // evens [2,2,4,4] -> *2 [4,4,8,8] -> distinct [4,8] -> take2 [4,8]
    assert_eq!(jade::run(src).unwrap(), vec!["4-8"]);
}

#[test]
fn type_checks() {
    // any/all lambda must return bool
    assert!(jade::check("fun main() { print([1,2].any { x -> x }) }").is_err());
    // flatMap lambda must return a list
    assert!(jade::check("fun main() { print([1,2].flatMap { x -> x }) }").is_err());
}
