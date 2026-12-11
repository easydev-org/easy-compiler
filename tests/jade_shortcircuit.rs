// Jade: `&&`/`||` now short-circuit. The right operand is not evaluated when the left already
// decides the result -- so `j > 0 && r[j-1] > r[j]` and `j <= 0 || r[j-1] > r[j]` are safe at
// j == 0 (no out-of-range access), without nested-if workarounds.
use easy_lang_compiler::jade;

#[test]
fn and_or_truth_tables() {
    assert_eq!(jade::run("fun main() { print(true && true)\nprint(true && false)\nprint(false && true) }").unwrap(), vec!["true", "false", "false"]);
    assert_eq!(jade::run("fun main() { print(false || true)\nprint(false || false)\nprint(true || false) }").unwrap(), vec!["true", "false", "true"]);
}

#[test]
fn and_short_circuits_right() {
    // j == 0: the right side r[j-1] is never evaluated.
    assert_eq!(jade::run("fun main() { val r = [3,1,2]\nvar j = 0\nprint(j > 0 && r[j-1] > r[j]) }").unwrap(), vec!["false"]);
}

#[test]
fn or_short_circuits_right() {
    assert_eq!(jade::run("fun main() { val r = [3,1,2]\nvar j = 0\nprint(j <= 0 || r[j-1] > r[j]) }").unwrap(), vec!["true"]);
}

#[test]
fn right_side_effect_skipped() {
    // If && evaluated both sides, 1/0 would run. It must not.
    assert_eq!(jade::run("fun main() { var ok = false\nvar hit = 0\nval f = false && (hit == (1/0))\nprint(f) }").unwrap(), vec!["false"]);
}

#[test]
fn short_circuit_evaluates_right_when_needed() {
    // when the left does not decide, the right must be evaluated
    assert_eq!(jade::run("fun main() { print(true && (5 > 3))\nprint(false || (5 > 3)) }").unwrap(), vec!["true", "true"]);
}

#[test]
fn insertion_sort_guard_without_nested_if() {
    // the clean guard `j > 0 && r[j-1] > r[j]` now works directly
    let src = "fun [i64].srt() -> [i64] { var r = [] + self\nvar i = 1\nwhile i < r.len() { var j = i\nwhile j > 0 && r[j-1] > r[j] { val t = r[j-1]\nr[j-1] = r[j]\nr[j] = t\nj = j - 1 }\ni = i + 1 }\nreturn r }\nfun main() { print([4,2,5,1,3].srt().join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1-2-3-4-5"]);
}
