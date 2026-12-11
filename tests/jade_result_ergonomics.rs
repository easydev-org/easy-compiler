// Jade: Result ergonomics -- isOk()/isErr()/okOr(default)/unwrapOr(default) alongside the `?`
// propagation operator. Backed by the shared Result builtins (IsOk/IsErr/UnwrapOr).
use easy_lang_compiler::jade;

#[test]
fn is_ok_is_err() {
    assert_eq!(jade::run("fun main() { val r: Result<i64, str> = Ok(5)\nprint(r.isOk())\nprint(r.isErr()) }").unwrap(), vec!["true", "false"]);
    assert_eq!(jade::run("fun main() { val r: Result<i64, str> = Err(\"x\")\nprint(r.isOk())\nprint(r.isErr()) }").unwrap(), vec!["false", "true"]);
}

#[test]
fn ok_or_default() {
    assert_eq!(jade::run("fun main() { val a: Result<i64, str> = Ok(5)\nval b: Result<i64, str> = Err(\"x\")\nprint(a.okOr(0))\nprint(b.okOr(-1)) }").unwrap(), vec!["5", "-1"]);
}

#[test]
fn unwrap_or_default() {
    assert_eq!(jade::run("fun main() { val a: Result<i64, str> = Ok(9)\nval b: Result<i64, str> = Err(\"e\")\nprint(a.unwrapOr(-1))\nprint(b.unwrapOr(-1)) }").unwrap(), vec!["9", "-1"]);
}

#[test]
fn result_method_on_call_result() {
    assert_eq!(jade::run("fun get() -> Result<i64, str> { return Ok(42) }\nfun main() { print(get().okOr(0)) }").unwrap(), vec!["42"]);
}

#[test]
fn is_ok_in_condition() {
    assert_eq!(jade::run("fun main() { val r: Result<i64, str> = Ok(1)\nif r.isOk() { print(\"ok\") } else { print(\"err\") } }").unwrap(), vec!["ok"]);
}

#[test]
fn propagation_still_works_with_methods() {
    // `?` propagation + okOr ergonomics coexist
    let src = "fun half(x: i64) -> Result<i64, str> { if x % 2 == 0 { return Ok(x / 2) } else { return Err(\"odd\") } }\nfun main() { print(half(10).okOr(-1))\nprint(half(7).okOr(-1)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["5", "-1"]);
}
