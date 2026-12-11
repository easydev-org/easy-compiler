// Jade: extension functions -- `fun Recv.name(...) { ... }` add methods to existing types
// (String/Int/struct) without modifying them. `recv.name(...)` lowers to a mangled call with
// the receiver as the first argument; works with args, defaults, and custom receivers.
use easy_lang_compiler::jade;

#[test]
fn string_extension() {
    assert_eq!(jade::run("fun String.shout() -> str { return self.uppercase() }\nfun main() { print(\"hi\".shout()) }").unwrap(), vec!["HI"]);
    // with an argument
    assert_eq!(jade::run("fun String.repeatN(n: i64) -> str { var s = \"\"\nfor i in 0 until n { s = s + self }\nreturn s }\nfun main() { print(\"ab\".repeatN(3)) }").unwrap(), vec!["ababab"]);
}

#[test]
fn int_extension() {
    assert_eq!(jade::run("fun Int.double() -> i64 { return self * 2 }\nfun main() { print(21.double()) }").unwrap(), vec!["42"]);
}

#[test]
fn struct_extension() {
    let src = "struct P { x: i64 }\nfun P.bump() -> i64 { return self.x + 1 }\nfun main() { val p: P = P { x: 5 }\nprint(p.bump()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["6"]);
}

#[test]
fn extension_with_default_arg() {
    assert_eq!(jade::run("fun Int.plusN(n: i64 = 10) -> i64 { return self + n }\nfun main() { print(5.plusN())\nprint(5.plusN(1)) }").unwrap(), vec!["15", "6"]);
}

#[test]
fn extension_does_not_shadow_builtin() {
    // builtin string method still wins over a same-named extension
    let src = "fun String.len() -> str { return \"nope\" }\nfun main() { print(\"hello\".len()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["5"]);
}

#[test]
fn extension_wrong_arg_type_is_error() {
    let src = "fun Int.plusS(s: str) -> i64 { return self }\nfun main() { print(5.plusS(1)) }";
    assert!(jade::check(src).is_err(), "extension arg type must be checked");
}
