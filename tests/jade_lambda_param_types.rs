// Jade: lambda parameter type inference at call/receiver sites -- in map/filter/forEach/let the
// lambda parameter inherits the element (or receiver) type, so method calls on it resolve.
use easy_lang_compiler::jade;

#[test]
fn map_param_is_element_type() {
    // element type str -> s.uppercase() resolves
    assert_eq!(jade::run("fun main() { print([\"a\",\"b\",\"c\"].map { s -> s.uppercase() }.len()) }").unwrap(), vec!["3"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].map { x -> x.toString() }.len()) }").unwrap(), vec!["3"]);
}

#[test]
fn filter_param_method() {
    assert_eq!(jade::run("fun main() { print([\"aa\",\"b\",\"ccc\"].filter { s -> s.len() > 1 }.len()) }").unwrap(), vec!["2"]);
}

#[test]
fn let_param_method_chain() {
    assert_eq!(jade::run("fun main() { print([1,2,3].let { s -> s.sum() }) }").unwrap(), vec!["6"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].let { s -> s.join(\"-\") }) }").unwrap(), vec!["1-2-3"]);
}

#[test]
fn int_element_lambdas_still_work() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].filter { x -> x % 2 == 0 }.map { x -> x * 10 }.sum()) }").unwrap(), vec!["60"]);
}
