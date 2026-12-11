// Jade: full nullable semantics -- null is a DISTINCT value, not the i64 sentinel 0,
// so a real 0 is never mistaken for null.
use easy_lang_compiler::jade;

#[test]
fn zero_is_not_null() {
    // A nullable holding a real 0 must NOT be replaced by the elvis default.
    assert_eq!(jade::run("fun main() { val x: i64? = 0\nprint(x ?: 5) }").unwrap(), vec!["0"]);
    assert_eq!(jade::run("fun main() { val x: i64? = 42\nprint(x ?: 5) }").unwrap(), vec!["42"]);
    // null still takes the default.
    assert_eq!(jade::run("fun main() { val x: i64? = null\nprint(x ?: 5) }").unwrap(), vec!["5"]);
}

#[test]
fn chained_elvis_distinguishes_zero() {
    // a = 0 is present, so a ?: b ?: 9 == 0 (not 9).
    assert_eq!(jade::run("fun main() { val a: i64? = 0\nval b: i64? = null\nprint(a ?: b ?: 9) }").unwrap(), vec!["0"]);
    // both null -> fall to 9.
    assert_eq!(jade::run("fun main() { val a: i64? = null\nval b: i64? = null\nprint(a ?: b ?: 9) }").unwrap(), vec!["9"]);
}

#[test]
fn safe_call_on_non_null_zero_length() {
    // Empty string is non-null: len() == 0, so ?: -1 must yield 0.
    assert_eq!(jade::run("fun main() { val s: str? = \"\"\nprint(s?.len() ?: -1) }").unwrap(), vec!["0"]);
    assert_eq!(jade::run("fun main() { val s: str? = null\nprint(s?.len() ?: -1) }").unwrap(), vec!["-1"]);
}

#[test]
fn empty_list_first_is_null_element_zero_is_not() {
    // first() of a list whose element is 0 returns 0, not the default.
    assert_eq!(jade::run("fun main() { print([0, 5].first() ?: -1) }").unwrap(), vec!["0"]);
    assert_eq!(jade::run("fun main() { val e: [i64] = []\nprint(e.first() ?: -1) }").unwrap(), vec!["-1"]);
}

#[test]
fn null_narrowing_still_works() {
    assert_eq!(jade::run("fun main() { val x: i64? = 42\nif x != null { print(x + 1) } else { print(-1) } }").unwrap(), vec!["43"]);
    assert_eq!(jade::run("fun main() { val x: i64? = null\nif x != null { print(x + 1) } else { print(-1) } }").unwrap(), vec!["-1"]);
}
