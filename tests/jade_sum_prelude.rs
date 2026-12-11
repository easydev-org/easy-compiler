// Jade: list `sum` migrated to the std prelude (Jade source), coexisting with struct/data-class
// `sum()` methods thanks to type-aware dispatch.
use easy_lang_compiler::jade;

#[test]
fn list_sum_via_prelude() {
    assert_eq!(jade::run("fun main() { print([1,2,3,4].sum()) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun main() { print([].sum()) }").unwrap(), vec!["0"]);
    assert_eq!(jade::run("fun main() { print([5].sum()) }").unwrap(), vec!["5"]);
}

#[test]
fn struct_sum_coexists_with_list_sum() {
    let src = "struct P { x: i64, y: i64\nfun sum() -> i64 { return self.x + self.y } }\nfun main() { val p: P = P { x: 3, y: 4 }\nprint(p.sum())\nprint([1,2,3].sum()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7", "6"]);
}

#[test]
fn data_class_sum_coexists_with_list_sum() {
    let src = "data class P(x: i64, y: i64) { fun sum() -> i64 { return self.x + self.y } }\nfun main() { print(P(3,4).sum())\nprint([5,6].sum()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7", "11"]);
}

#[test]
fn sum_after_transformation() {
    assert_eq!(jade::run("fun main() { print([1,2,3].map { x -> x * 2 }.sum()) }").unwrap(), vec!["12"]);
}
