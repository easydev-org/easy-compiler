// Jade: scope functions -- `recv.let { x -> .. }` (like Kotlin's let): apply a function whose
// parameter is the receiver, returning the body's value. The lambda parameter is bound to the
// receiver's static type.
use easy_lang_compiler::jade;

#[test]
fn let_on_int() {
    assert_eq!(jade::run("fun main() { print(5.let { x -> x * 2 }) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { print(3.let { x -> x + 100 }.let { y -> y * 2 }) }").unwrap(), vec!["206"]);
}

#[test]
fn let_on_string() {
    assert_eq!(jade::run("fun main() { print(\"hi\".let { s -> s + \"!\" }) }").unwrap(), vec!["hi!"]);
}

#[test]
fn let_on_list_and_result() {
    assert_eq!(jade::run("fun main() { print([1,2,3].let { xs -> len(xs) }) }").unwrap(), vec!["3"]);
    assert_eq!(jade::run("fun main() { print(Ok(7).let { r -> r.okOr(-1) }) }").unwrap(), vec!["7"]);
}

#[test]
fn let_chained_transforms() {
    // the value flows through the scope block and out
    assert_eq!(jade::run("fun main() { val r = 10.let { a -> a * a }\nprint(r) }").unwrap(), vec!["100"]);
}
