// Jade: list `contains` migrated to the std prelude (Jade source), while string `contains`
// keeps the string path. Type-aware dispatch lets the two same-named methods coexist.
use easy_lang_compiler::jade;

#[test]
fn list_contains_via_prelude() {
    assert_eq!(jade::run("fun main() { print([1,2,3].contains(2))\nprint([1,2,3].contains(9)) }").unwrap(), vec!["true", "false"]);
    assert_eq!(jade::run("fun main() { print([10,20,30].contains(30)) }").unwrap(), vec!["true"]);
}

#[test]
fn string_contains_still_builtin() {
    assert_eq!(jade::run("fun main() { print(\"hello\".contains(\"ell\"))\nprint(\"hello\".contains(\"xyz\")) }").unwrap(), vec!["true", "false"]);
}

#[test]
fn list_and_string_contains_coexist() {
    let src = "fun main() { val xs = [1,2]\nprint(xs.contains(1))\nprint(\"abc\".contains(\"b\"))\nprint(xs.contains(9))\nprint(\"abc\".contains(\"z\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["true", "true", "false", "false"]);
}

#[test]
fn list_contains_in_condition() {
    assert_eq!(jade::run("fun main() { if [1,2,3].contains(2) { print(\"yes\") } else { print(\"no\") } }").unwrap(), vec!["yes"]);
}
