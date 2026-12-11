// Jade: type conversions -- Int/Bool .toString() and String .to_int(), plus Kotlin-named
// uppercase/lowercase string aliases.
use easy_lang_compiler::jade;

#[test]
fn toString_and_toInt() {
    assert_eq!(jade::run("fun main() { val n = 42\nprint(n.toString()) }").unwrap(), vec!["42"]);
    assert_eq!(jade::run("fun main() { val n = 7\nprint(\"n=\" + n.toString()) }").unwrap(), vec!["n=7"]);
    assert_eq!(jade::run("fun main() { val s = \"123\"\nprint(s.to_int() + 1) }").unwrap(), vec!["124"]);
    assert_eq!(jade::run("fun main() { val n = 99\nprint(n.toString().to_int()) }").unwrap(), vec!["99"]);
    // non-numeric parse yields 0 (no exceptions)
    assert_eq!(jade::run("fun main() { print(\"xyz\".to_int()) }").unwrap(), vec!["0"]);
}

#[test]
fn uppercase_lowercase_aliases() {
    assert_eq!(jade::run("fun main() { print(\"hi\".uppercase())\nprint(\"HI\".lowercase()) }").unwrap(), vec!["HI", "hi"]);
}
