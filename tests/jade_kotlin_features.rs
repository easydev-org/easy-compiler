// Jade: Kotlin-grade control-flow essentials -- break/continue, else-if chains,
// compound assignment (+= -= *= /= %=), and type inference (val x = expr).
use easy_lang_compiler::jade;

#[test]
fn break_and_continue_in_while() {
    assert_eq!(jade::run("fun main() { var i: i64 = 0\nwhile i < 10 { if i == 3 { break }\ni = i + 1 }\nprint(i) }").unwrap(), vec!["3"]);
    // sum 1..5 skipping 3 = 1+2+4+5 = 12
    assert_eq!(jade::run("fun main() { var i: i64 = 0\nvar s: i64 = 0\nwhile i < 5 { i = i + 1\nif i == 3 { continue }\ns = s + i }\nprint(s) }").unwrap(), vec!["12"]);
}

#[test]
fn break_and_continue_in_for() {
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor x in [1,2,3,4,5] { if x == 4 { break }\ns = s + x }\nprint(s) }").unwrap(), vec!["6"]);
    // 1+3+4 = 8
    assert_eq!(jade::run("fun main() { var s: i64 = 0\nfor x in [1,2,3,4] { if x == 2 { continue }\ns = s + x }\nprint(s) }").unwrap(), vec!["8"]);
}

#[test]
fn else_if_chain() {
    assert_eq!(jade::run("fun main() { var x: i64 = 2\nif x == 1 { print(1) } else if x == 2 { print(2) } else { print(3) } }").unwrap(), vec!["2"]);
    assert_eq!(jade::run("fun main() { var x: i64 = 9\nif x == 1 { print(1) } else if x == 2 { print(2) } else if x == 9 { print(9) } else { print(0) } }").unwrap(), vec!["9"]);
    assert_eq!(jade::run("fun main() { var x: i64 = 7\nif x == 1 { print(1) } else if x == 2 { print(2) } else { print(3) } }").unwrap(), vec!["3"]);
}

#[test]
fn compound_assignment() {
    assert_eq!(jade::run("fun main() { var s: i64 = 5\ns += 3\nprint(s) }").unwrap(), vec!["8"]);
    assert_eq!(jade::run("fun main() { var s: i64 = 5\ns -= 3\nprint(s) }").unwrap(), vec!["2"]);
    assert_eq!(jade::run("fun main() { var s: i64 = 5\ns *= 3\nprint(s) }").unwrap(), vec!["15"]);
    assert_eq!(jade::run("fun main() { var s: i64 = 9\ns /= 3\nprint(s) }").unwrap(), vec!["3"]);
    assert_eq!(jade::run("fun main() { var s: i64 = 10\ns %= 3\nprint(s) }").unwrap(), vec!["1"]);
}

#[test]
fn type_inference() {
    assert_eq!(jade::run("fun main() { val x = 42\nprint(x) }").unwrap(), vec!["42"]);
    assert_eq!(jade::run("fun main() { val s = \"hi\"\nprint(s.upper()) }").unwrap(), vec!["HI"]);
    assert_eq!(jade::run("fun main() { val xs = [1, 2, 3]\nprint(len(xs)) }").unwrap(), vec!["3"]);
    // inferred type still participates in later checks
    assert_eq!(jade::run("fun main() { val x = 5\nval y: i64 = x + 1\nprint(y) }").unwrap(), vec!["6"]);
    // inferred type mismatch is still caught
    assert!(jade::lower_ssa("fun main() { val x = 5\nval y: str = x\nprint(y) }").is_err());
}
