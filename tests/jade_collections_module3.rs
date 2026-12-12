// Jade: Kotlin-style collection properties and operators (written as ordinary language features, not
// per-language VM builtins):
//   * `.size` / `.length` / `.isEmpty` / `.isNotEmpty` properties on lists/maps/strings (Map.size ==
//     Kotlin's Map.size); a STRUCT field named `size` is NOT hijacked (the receiver type disambiguates);
//   * `zipWithNext()` -> [(T,T)] adjacent pairs;
//   * Map `.size`/`.isEmpty`/`.isNotEmpty` for groupBy/associateBy results.
use easy_lang_compiler::jade;

fn run(src: &str) -> Vec<String> { jade::run(src).unwrap() }

#[test]
fn list_properties() {
    assert_eq!(run("fun main() { print([1,2,3].size) }"), vec!["3"]);
    assert_eq!(run("fun main() { print([].size) }"), vec!["0"]);
    assert_eq!(run("fun main() { print([].isEmpty) }"), vec!["true"]);
    assert_eq!(run("fun main() { print([1].isEmpty) }"), vec!["false"]);
    assert_eq!(run("fun main() { print([1].isNotEmpty) }"), vec!["true"]);
    assert_eq!(run("fun main() { val xs: [i64] = [4,5,6]\nprint(xs.size) }"), vec!["3"]);
}

#[test]
fn string_properties() {
    assert_eq!(run("fun main() { print(\"hello\".length) }"), vec!["5"]);
    assert_eq!(run("fun main() { print(\"abc\".size) }"), vec!["3"]);
    assert_eq!(run("fun main() { print(\"\".isEmpty) }"), vec!["true"]);
    assert_eq!(run("fun main() { print(\"x\".isNotEmpty) }"), vec!["true"]);
}

#[test]
fn map_properties_from_grouping() {
    // groupBy -> Map<K,[T]>; associateBy -> Map<K,T>; .size/.isEmpty must work (Kotlin Map.size).
    assert_eq!(run("fun main() { val g = [1,2,3,4].groupBy { x -> x % 2 }\nprint(g.size) }"), vec!["2"]);
    assert_eq!(run("fun main() { val m = [1,2,3].associateBy { x -> x }\nprint(m.size) }"), vec!["3"]);
    assert_eq!(run("fun main() { val g = [1,2,3,4].groupBy { x -> x % 2 }\nprint(g.isEmpty) }"), vec!["false"]);
}

#[test]
fn struct_field_named_size_is_not_a_property() {
    // The type-aware rewrite must leave struct fields alone even when named like a collection property.
    assert_eq!(run("struct S { size: i64, name: str }\nfun main() { val s = S { size: 7, name: \"x\" }\nprint(s.size)\nprint(s.name) }"),
               vec!["7", "x"]);
}

#[test]
fn zip_with_next() {
    assert_eq!(run("fun main() { print([1,2,3,4].zipWithNext().len()) }"), vec!["3"]);
    assert_eq!(run("fun main() { val p = [1,2,3].zipWithNext()\nprint(p[0].first)\nprint(p[0].second)\nprint(p[1].first)\nprint(p[1].second) }"),
               vec!["1", "2", "2", "3"]);
    assert_eq!(run("fun main() { print([].zipWithNext().len()) }"), vec!["0"]);
    assert_eq!(run("fun main() { print([5].zipWithNext().len()) }"), vec!["0"]);
}
