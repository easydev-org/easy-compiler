// Jade: integer math builtins abs / min / max.
use easy_lang_compiler::jade;

#[test]
fn math_builtins() {
    assert_eq!(jade::run("fun main() { print(abs(0 - 5))\nprint(abs(5)) }").unwrap(), vec!["5", "5"]);
    assert_eq!(jade::run("fun main() { print(min(3, 7))\nprint(max(3, 7)) }").unwrap(), vec!["3", "7"]);
    assert_eq!(jade::run("fun main() { print(min(9, 2) + max(9, 2)) }").unwrap(), vec!["11"]);
}

#[test]
fn math_requires_int() {
    assert!(jade::lower_ssa("fun main() { print(abs(true)) }").is_err());
}
