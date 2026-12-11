// Jade: Map methods -- containsKey(k), getOrDefault(k, default), getOrNull(k).
use easy_lang_compiler::jade;

#[test]
fn contains_key() {
    assert_eq!(jade::run("fun main() { val m = mapOf(\"a\", 1, \"b\", 2)\nprint(m.containsKey(\"a\"))\nprint(m.containsKey(\"z\")) }").unwrap(), vec!["true", "false"]);
}

#[test]
fn get_or_default() {
    assert_eq!(jade::run("fun main() { val m = mapOf(\"a\", 1)\nprint(m.getOrDefault(\"a\", 99))\nprint(m.getOrDefault(\"z\", 99)) }").unwrap(), vec!["1", "99"]);
}

#[test]
fn get_or_null() {
    // missing -> null, combined with elvis
    assert_eq!(jade::run("fun main() { val m = mapOf(\"a\", 5)\nprint(m.getOrNull(\"a\") ?: -1)\nprint(m.getOrNull(\"z\") ?: -1) }").unwrap(), vec!["5", "-1"]);
}

#[test]
fn int_key_map_methods() {
    assert_eq!(jade::run("fun main() { val m = mapOf(1, 10, 2, 20)\nprint(m.containsKey(2))\nprint(m.getOrDefault(3, 0)) }").unwrap(), vec!["true", "0"]);
}
