// Jade: exhaustive `when` over enums -- omitting `else` is allowed when every variant is covered;
// a missing variant is a compile error; non-enum subjects still require `else`.
use easy_lang_compiler::jade;

#[test]
fn exhaustive_enum_when() {
    let src = "enum Color { RED, GREEN, BLUE }\nfun f(c: Color) -> i64 { return when c { Color.RED -> 1\nColor.GREEN -> 2\nColor.BLUE -> 3 } }\nfun main() { print(f(Color.RED))\nprint(f(Color.GREEN))\nprint(f(Color.BLUE)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1", "2", "3"]);
}

#[test]
fn exhaustive_enum_class_with_params() {
    let src = "enum class Op(sym: str) { ADD(\"+\"), SUB(\"-\") }\nfun ev(o: Op) -> i64 { return when o { Op.ADD -> 1\nOp.SUB -> 2 } }\nfun main() { print(ev(Op.ADD))\nprint(ev(Op.SUB)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1", "2"]);
}

#[test]
fn partial_enum_when_is_error() {
    let src = "enum Color { RED, GREEN, BLUE }\nfun f(c: Color) -> i64 { return when c { Color.RED -> 1 } }\nfun main() { print(f(Color.RED)) }";
    let e = jade::check(src).unwrap_err();
    assert!(format!("{}", e).contains("non-exhaustive"), "got: {}", e);
}

#[test]
fn enum_when_with_else_still_works() {
    assert_eq!(jade::run("enum Color { RED, GREEN }\nfun f(c: Color) -> i64 { return when c { Color.RED -> 1\nelse -> 0 } }\nfun main() { print(f(Color.GREEN)) }").unwrap(), vec!["0"]);
}

#[test]
fn non_enum_when_still_requires_else() {
    assert!(jade::check("fun main() { val x: i64 = 5\nprint(when x { 1 -> 10\n2 -> 20 }) }").is_err());
}
