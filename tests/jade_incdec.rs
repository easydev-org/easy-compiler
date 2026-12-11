// Jade: ++ / -- increment/decrement statements (Kotlin-common; desugar to i = i +/- 1).
use easy_lang_compiler::jade;

#[test]
fn increment_decrement() {
    assert_eq!(jade::run("fun main() { var i = 0\ni++\ni++\ni--\nprint(i) }").unwrap(), vec!["1"]);
    // in a loop: count up
    assert_eq!(jade::run("fun main() { var n = 0\nvar i = 0\nwhile i < 5 { n++\ni++ }\nprint(n) }").unwrap(), vec!["5"]);
}
