// Jade std prelude: implicitly-injected Jade source (not VM builtins) implementing collection
// helpers on top of the primitive operators. Also verifies first-class closures of any arity
// (via the unified Apply instruction) and user override of a prelude name.
use easy_lang_compiler::jade;

#[test]
fn prelude_total_average_product() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].total()) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { print([2,4,6,8].average()) }").unwrap(), vec!["5"]);
    assert_eq!(jade::run("fun main() { print([].average()) }").unwrap(), vec!["0"]);
    assert_eq!(jade::run("fun main() { print([1,2,3,4].product()) }").unwrap(), vec!["24"]);
}

#[test]
fn builtin_sum_still_available() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].sum()) }").unwrap(), vec!["10"]);
}

#[test]
fn user_can_override_prelude_name() {
    // The prelude is ordinary Jade source; a user definition with the same name wins.
    assert_eq!(jade::run("fun [i64].total() -> i64 { return 99 }\nfun main() { print([1,2,3].total()) }").unwrap(), vec!["99"]);
}

#[test]
fn first_class_closures_any_arity() {
    assert_eq!(jade::run("fun main() { val f = { a, b -> a + b }\nprint(f(3, 4)) }").unwrap(), vec!["7"]);
    assert_eq!(jade::run("fun main() { val g = { a, b, c -> a + b + c }\nprint(g(1, 2, 3)) }").unwrap(), vec!["6"]);
    assert_eq!(jade::run("fun main() { val g = { a, b, c, d -> a * b + c * d }\nprint(g(2, 3, 4, 5)) }").unwrap(), vec!["26"]);
    assert_eq!(jade::run("fun main() { val k = 100\nval g = { a, b, c -> a + b + c + k }\nprint(g(1, 2, 3)) }").unwrap(), vec!["106"]);
}
