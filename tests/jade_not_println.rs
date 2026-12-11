// Jade: logical not `!` and `println` (alias of print).
use easy_lang_compiler::jade;

#[test]
fn logical_not() {
    assert_eq!(jade::run("fun main() { print(!true)\nprint(!false) }").unwrap(), vec!["false", "true"]);
    assert_eq!(jade::run("fun main() { print(!(1 > 2)) }").unwrap(), vec!["true"]);
    assert_eq!(jade::run("fun main() { if !(1 == 1) { print(\"no\") } else { print(\"yes\") } }").unwrap(), vec!["yes"]);
}

#[test]
fn println_alias() {
    assert_eq!(jade::run("fun main() { println(\"hi\")\nprintln(42) }").unwrap(), vec!["hi", "42"]);
}

#[test]
fn not_requires_bool() {
    assert!(jade::lower_ssa("fun main() { print(!5) }").is_err());
}
