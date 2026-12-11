// Jade: map-result element type inference -- `xs.map { .. }.join(..)` resolves the produced element
// type, so a str-producing map can be joined by [str].join (and int by [i64].join).
use easy_lang_compiler::jade;

#[test]
fn map_str_then_join() {
    assert_eq!(jade::run("fun main() { print([\"a\",\"bb\"].map { s -> s.uppercase() }.join(\"-\")) }").unwrap(), vec!["A-BB"]);
}

#[test]
fn map_int_then_join() {
    assert_eq!(jade::run("fun main() { print([1,2].map { x -> x * 2 }.join(\"-\")) }").unwrap(), vec!["2-4"]);
}

#[test]
fn map_to_string_then_join() {
    assert_eq!(jade::run("fun main() { print([1,2,3].map { x -> x.toString() }.join(\",\")) }").unwrap(), vec!["1,2,3"]);
}

#[test]
fn map_then_sum() {
    assert_eq!(jade::run("fun main() { print([1,2,3].map { x -> x + 1 }.sum()) }").unwrap(), vec!["9"]);
}
