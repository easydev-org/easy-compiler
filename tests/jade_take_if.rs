// Jade: `takeIf` / `takeUnless` scope functions (Kotlin) -- `recv.takeIf { p -> .. }` returns recv
// when p(recv) is true, else null; `takeUnless` is the negation. The result is nullable, so it pairs
// naturally with `?:` / `?.`.
use easy_lang_compiler::jade;

#[test]
fn take_if_true_returns_receiver() {
    assert_eq!(jade::run("fun main() { print(5.takeIf { x -> x > 3 }) }").unwrap(), vec!["5"]);
}

#[test]
fn take_if_false_is_null() {
    assert_eq!(jade::run("fun main() { val r: i64? = 5.takeIf { x -> x > 10 }\nprint(r ?: -1) }").unwrap(), vec!["-1"]);
}

#[test]
fn take_unless_is_negation() {
    // 5.takeUnless { x > 3 } -> null (predicate true -> null)
    assert_eq!(jade::run("fun main() { val r: i64? = 5.takeUnless { x -> x > 3 }\nprint(r ?: -1) }").unwrap(), vec!["-1"]);
    // 5.takeUnless { x > 10 } -> 5
    assert_eq!(jade::run("fun main() { val r: i64? = 5.takeUnless { x -> x > 10 }\nprint(r ?: -1) }").unwrap(), vec!["5"]);
}

#[test]
fn take_if_elvis_chain() {
    assert_eq!(jade::run("fun main() { print(4.takeIf { x -> x % 2 == 0 } ?: 0) }").unwrap(), vec!["4"]);
    assert_eq!(jade::run("fun main() { print(3.takeIf { x -> x % 2 == 0 } ?: 0) }").unwrap(), vec!["0"]);
}
