// Jade: subject-less `when { cond -> expr ... else -> expr }` -- the idiomatic Kotlin
// replacement for if/else-if chains. First true condition wins; conditions must be bool.
use easy_lang_compiler::jade;

#[test]
fn subjectless_when_conditions() {
    assert_eq!(jade::run("fun main() { val n = 7\nval s = when { n < 0 -> \"neg\"\nn == 0 -> \"zero\"\nelse -> \"pos\" }\nprint(s) }").unwrap(), vec!["pos"]);
    assert_eq!(jade::run("fun main() { val x = 5\nprint(when { x > 3 -> 1\nx > 1 -> 2\nelse -> 3 }) }").unwrap(), vec!["1"]);
}

#[test]
fn subjectless_when_brace_form() {
    assert_eq!(jade::run("fun main() { val x = 2\nprint(when { x == 2 { 20 }\nelse { 0 } }) }").unwrap(), vec!["20"]);
}

#[test]
fn subjectless_when_rejects_non_bool() {
    assert!(jade::lower_ssa("fun main() { print(when { 5 -> 1\nelse -> 0 }) }").is_err());
}
