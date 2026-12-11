// Jade: Kotlin-style `when` arms -- `value -> expr` and multi-value `a, b -> expr`,
// alongside the existing `value { expr }` form.
use easy_lang_compiler::jade;

#[test]
fn when_arrow_arms() {
    assert_eq!(jade::run("fun main() { val x = 2\nval s = when x { 1 -> \"one\"\n2 -> \"two\"\nelse -> \"many\" }\nprint(s) }").unwrap(), vec!["two"]);
}

#[test]
fn when_multi_value_arm() {
    // weekends: 0, 6, 7
    let src = "fun main() { val s = when 6 { 0, 6, 7 -> \"weekend\"\nelse -> \"weekday\" }\nprint(s) }";
    assert_eq!(jade::run(src).unwrap(), vec!["weekend"]);
    let src2 = "fun main() { val s = when 3 { 0, 6, 7 -> \"weekend\"\nelse -> \"weekday\" }\nprint(s) }";
    assert_eq!(jade::run(src2).unwrap(), vec!["weekday"]);
}

#[test]
fn when_string_subject() {
    assert_eq!(jade::run("fun main() { val c = \"a\"\nprint(when c { \"a\" -> 1\n\"b\" -> 2\nelse -> 0 }) }").unwrap(), vec!["1"]);
}

#[test]
fn when_brace_form_still_works() {
    assert_eq!(jade::run("fun main() { val x = 1\nprint(when x { 1 { 10 }\nelse { 0 } }) }").unwrap(), vec!["10"]);
}
