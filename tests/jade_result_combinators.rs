// Jade: Result ergonomics -- getOrElse(default) plus the earlier isOk/isErr/okOr/unwrapOr.
// (Result `.map{}/.andThen{}` would collide with list `.map` in the untyped lowerer and are
// expressed via user functions taking a function-typed parameter.)
use easy_lang_compiler::jade;

#[test]
fn result_get_or_else() {
    assert_eq!(jade::run("fun main() { val a: Result<i64, str> = Ok(9)\nval b: Result<i64, str> = Err(\"e\")\nprint(a.getOrElse(0))\nprint(b.getOrElse(0)) }").unwrap(), vec!["9", "0"]);
}

#[test]
fn result_map_via_user_function() {
    // A user-defined higher-order helper over Result (function-typed parameter).
    let src = "fun resultMap(r: Result<i64, str>, f: (i64) -> i64) -> Result<i64, str> { if r.isOk() { return Ok(f(r.okOr(0))) } else { return r } }\nfun main() { val d = { x -> x * 2 }\nprint(resultMap(Ok(5), d).okOr(-1))\nval e: Result<i64, str> = Err(\"e\")\nprint(resultMap(e, d).okOr(-1)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["10", "-1"]);
}

#[test]
fn result_ergonomics_together() {
    let src = "fun safeDiv(a: i64, b: i64) -> Result<i64, str> { if b == 0 { return Err(\"z\") } else { return Ok(a / b) } }\nfun main() { print(safeDiv(10,2).getOrElse(-1))\nprint(safeDiv(10,0).getOrElse(-1))\nprint(safeDiv(10,0).isErr()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["5", "-1", "true"]);
}
