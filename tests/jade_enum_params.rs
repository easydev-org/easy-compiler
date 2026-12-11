// Jade: enum classes with constructor parameters and per-variant data.
// `enum class Op(sym: str) { ADD("+"), SUB("-") }` — variants carry fields read via `.sym`.
use easy_lang_compiler::jade;

#[test]
fn enum_class_string_param() {
    let src = "enum class Op(sym: str) { ADD(\"+\"), SUB(\"-\") }\nfun main() { val o = Op.ADD\nprint(o.name)\nprint(o.sym) }";
    assert_eq!(jade::run(src).unwrap(), vec!["ADD", "+"]);
}

#[test]
fn enum_class_int_param() {
    let src = "enum class Pri(n: i64) { LOW(1), HIGH(10) }\nfun main() { print(Pri.LOW.n)\nprint(Pri.HIGH.n) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1", "10"]);
}

#[test]
fn enum_class_params_with_ordinal() {
    let src = "enum class Op(sym: str) { ADD(\"+\"), SUB(\"-\") }\nfun main() { print(Op.SUB.ordinal)\nprint(Op.SUB.sym) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1", "-"]);
}

#[test]
fn plain_enums_still_work() {
    assert_eq!(jade::run("enum Color { RED, GREEN }\nfun main() { print(Color.GREEN.name)\nprint(Color.RED.ordinal) }").unwrap(), vec!["GREEN", "0"]);
}

#[test]
fn enum_class_equality() {
    let src = "enum class Op(sym: str) { ADD(\"+\"), SUB(\"-\") }\nfun main() { print(Op.ADD == Op.ADD)\nprint(Op.ADD == Op.SUB) }";
    assert_eq!(jade::run(src).unwrap(), vec!["true", "false"]);
}

#[test]
fn wrong_constructor_arity_is_error() {
    let src = "enum class Op(sym: str) { ADD }\nfun main() { print(Op.ADD) }";
    assert!(jade::check(src).is_err(), "variant must supply constructor args");
}
