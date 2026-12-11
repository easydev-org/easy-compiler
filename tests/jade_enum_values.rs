// Jade: `EnumName.values()` (and `.entries`) returns all variants as a list, enabling iteration,
// indexing, and `len()` -- a core Kotlin enum capability.
use easy_lang_compiler::jade;

#[test]
fn values_len() {
    assert_eq!(jade::run("enum Color { RED, GREEN, BLUE }\nfun main() { print(Color.values().len()) }").unwrap(), vec!["3"]);
}

#[test]
fn values_index_and_members() {
    let src = "enum Color { RED, GREEN, BLUE }\nfun main() { val cs = Color.values()\nprint(cs[0].name)\nprint(cs[2].name)\nprint(cs[1].ordinal) }";
    assert_eq!(jade::run(src).unwrap(), vec!["RED", "BLUE", "1"]);
}

#[test]
fn values_iteration() {
    assert_eq!(jade::run("enum Color { RED, GREEN }\nfun main() { for c in Color.values() { print(c.name) } }").unwrap(), vec!["RED", "GREEN"]);
}

#[test]
fn values_with_constructor_params() {
    let src = "enum class Op(sym: str) { ADD(\"+\"), SUB(\"-\") }\nfun main() { val ops = Op.values()\nprint(ops[0].sym)\nprint(ops[1].sym) }";
    assert_eq!(jade::run(src).unwrap(), vec!["+", "-"]);
}
