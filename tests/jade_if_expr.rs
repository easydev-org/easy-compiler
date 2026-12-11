// Jade: `if` works as both an expression (yields a value; both arms same type; needs else)
// and a statement (blocks of statements). Kotlin-style.
use easy_lang_compiler::jade;

#[test]
fn if_expression_yields_value() {
    assert_eq!(jade::run("fun main() { val x: i64 = if 1 < 2 { 10 } else { 20 }\nprint(x) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { val x: i64 = if 1 > 2 { 10 } else { 20 }\nprint(x) }").unwrap(), vec!["20"]);
    assert_eq!(jade::run("fun main() { print(if true { 7 } else { 8 }) }").unwrap(), vec!["7"]);
}

#[test]
fn if_expression_type_checked() {
    assert!(jade::lower_ssa("fun main() { val x: i64 = if true { 1 } else { false }\nprint(x) }").is_err(), "arm types must match");
    assert!(jade::lower_ssa("fun main() { val x: i64 = if true { 1 }\nprint(x) }").is_err(), "if-expression needs else");
}

#[test]
fn if_statement_still_works() {
    assert_eq!(jade::run("fun main() { var x: i64 = 0\nif 1 < 2 { x = 10 } else { x = 20 }\nprint(x) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { if true { print(1) }\nprint(2) }").unwrap(), vec!["1", "2"]);
}
