// Jade: `when subj { v { expr } … else { expr } }` — Kotlin-style multi-branch expression.
// First arm whose value equals the subject wins; `else` is the required catch-all.
use easy_lang_compiler::jade;

#[test]
fn when_matches_branches() {
    assert_eq!(jade::run("fun main() { val x: i64 = 2\nval s: str = when x { 1 { \"one\" }\n2 { \"two\" }\nelse { \"many\" } }\nprint(s) }").unwrap(), vec!["two"]);
    assert_eq!(jade::run("fun main() { val x: i64 = 9\nval s: str = when x { 1 { \"one\" }\nelse { \"other\" } }\nprint(s) }").unwrap(), vec!["other"]);
    assert_eq!(jade::run("fun main() { val x: i64 = 1\nprint(when x { 1 { 10 }\n2 { 20 }\nelse { 0 } }) }").unwrap(), vec!["10"]);
}

#[test]
fn when_requires_else_and_consistent_type() {
    assert!(jade::lower_ssa("fun main() { val x: i64 = 1\nprint(when x { 1 { 10 } }) }").is_err(), "when needs else");
    assert!(jade::lower_ssa("fun main() { val x: i64 = 1\nval s: i64 = when x { 1 { 10 }\nelse { \"str\" } }\nprint(s) }").is_err(), "arm types must match");
}
