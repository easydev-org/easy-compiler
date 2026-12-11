// Jade: a Map type -- mapOf(k,v,...) literal, m[k] lookup, m.keys/m.values, plus groupBy and
// associateBy built on it. Maps lower to the shared dict runtime (NewDict/DictGet/DictSet).
use easy_lang_compiler::jade;

#[test]
fn map_literal_and_lookup() {
    assert_eq!(jade::run("fun main() { val m = mapOf(\"a\", 1, \"b\", 2)\nprint(m[\"a\"])\nprint(m[\"b\"]) }").unwrap(), vec!["1", "2"]);
    assert_eq!(jade::run("fun main() { val m = mapOf(1, 100, 2, 200)\nprint(m[2]) }").unwrap(), vec!["200"]);
}

#[test]
fn map_keys_and_values() {
    assert_eq!(jade::run("fun main() { val m = mapOf(\"x\", 10, \"y\", 20)\nprint(m.keys.len())\nprint(m.values.len()) }").unwrap(), vec!["2", "2"]);
}

#[test]
fn associate_by() {
    // last value wins for duplicate keys
    assert_eq!(jade::run("fun main() { val m = [1,2,3,4].associateBy { x -> x % 2 }\nprint(m[0])\nprint(m[1]) }").unwrap(), vec!["4", "3"]);
}

#[test]
fn group_by() {
    let src = "fun main() { val g = [1,2,3,4,5,6].groupBy { x -> x % 3 }\nprint(g[0].len())\nprint(g[1].len())\nprint(g[2].len()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["2", "2", "2"]);
    assert_eq!(jade::run("fun main() { val g = [1,2,3,4].groupBy { x -> x % 2 }\nprint(g[0].join(\"-\")) }").unwrap(), vec!["2-4"]);
}

#[test]
fn list_index_still_works() {
    // Map now uses the same index op; list indexing is unaffected.
    assert_eq!(jade::run("fun main() { val xs = [10,20,30]\nprint(xs[1]) }").unwrap(), vec!["20"]);
}

#[test]
fn map_value_type_checked() {
    // m[k] on a Map is typed V; arithmetic is allowed on an int-valued map.
    assert_eq!(jade::run("fun main() { val m = mapOf(\"p\", 3, \"q\", 4)\nprint(m[\"p\"] + m[\"q\"]) }").unwrap(), vec!["7"]);
}
