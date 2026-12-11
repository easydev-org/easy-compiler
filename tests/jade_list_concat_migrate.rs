// Jade: (1) list concatenation `[T] + [T]` as a language primitive, and (2) `reversed` migrated
// from a VM builtin to the Jade std prelude (implemented with `+`/index/len/while in Jade).
use easy_lang_compiler::jade;

#[test]
fn list_concatenation() {
    assert_eq!(jade::run("fun main() { print(([1,2] + [3,4]).join(\"-\")) }").unwrap(), vec!["1-2-3-4"]);
    // build a list in a loop via concat
    assert_eq!(jade::run("fun main() { var r: [i64] = []\nfor i in 0 until 3 { r = r + [i * 10] }\nprint(r.join(\"-\")) }").unwrap(), vec!["0-10-20"]);
}

#[test]
fn reversed_is_prelude_jade() {
    // This call is served by the Jade-source prelude, not a VM builtin.
    assert_eq!(jade::run("fun main() { val r = [1,2,3].reversed()\nprint(r[0])\nprint(r[2]) }").unwrap(), vec!["3", "1"]);
    assert_eq!(jade::run("fun main() { print([10,20,30,40].reversed().join(\"-\")) }").unwrap(), vec!["40-30-20-10"]);
    // empty list reverses to empty
    assert_eq!(jade::run("fun main() { val e: [i64] = []\nprint(e.reversed().len()) }").unwrap(), vec!["0"]);
}

#[test]
fn concat_type_checked() {
    assert!(jade::check("fun main() { print([1] + [\"x\"]) }").is_err(), "cannot concat incompatible list element types");
}
