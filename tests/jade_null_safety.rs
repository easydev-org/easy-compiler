// Jade: null-safe call `?.` and elvis `?:` -- the natural extension of T? / null-narrowing.
// Null is the i64 sentinel 0; `a ?: b` yields b when a is null, else a; `a?.m()` yields
// null (0) when a is null, else a.m().
use easy_lang_compiler::jade;

#[test]
fn elvis_operator() {
    assert_eq!(jade::run("fun main() { val x: i64? = null\nprint(x ?: 5) }").unwrap(), vec!["5"]);
    assert_eq!(jade::run("fun main() { val x: i64? = 42\nprint(x ?: 5) }").unwrap(), vec!["42"]);
    assert_eq!(jade::run("fun main() { val a: i64? = null\nval b: i64? = null\nprint(a ?: b ?: 9) }").unwrap(), vec!["9"]);
    assert_eq!(jade::run("fun main() { val x: i64? = null\nprint(x ?: (3 + 4)) }").unwrap(), vec!["7"]);
}

#[test]
fn safe_call() {
    // null receiver -> default via elvis
    assert_eq!(jade::run("fun main() { val s: str? = null\nprint(s?.len() ?: -1) }").unwrap(), vec!["-1"]);
    // non-null receiver -> method runs
    assert_eq!(jade::run("fun main() { val s: str? = \"hello\"\nprint(s?.len() ?: -1) }").unwrap(), vec!["5"]);
    assert_eq!(jade::run("fun main() { val s: str? = null\nprint(s?.upper() ?: \"none\") }").unwrap(), vec!["none"]);
    assert_eq!(jade::run("fun main() { val s: str? = \"hi\"\nprint(s?.upper() ?: \"none\") }").unwrap(), vec!["HI"]);
}

#[test]
fn nullable_binding_accepts_null() {
    assert_eq!(jade::run("fun main() { val s: str? = null\nprint(s ?: \"d\") }").unwrap(), vec!["d"]);
}
