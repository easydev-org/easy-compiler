// Jade: struct member methods -- defined inside `struct`, with `self` bound to the receiver,
// called as `value.method(args)`. Lowered to mangled `Struct_method(self, ...)` functions.
use easy_lang_compiler::jade;

#[test]
fn method_no_args() {
    let src = "struct Point { x: i64, y: i64\nfun sum() -> i64 { return self.x + self.y } }\nfun main() { val p: Point = Point { x: 3, y: 4 }\nprint(p.sum()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7"]);
}

#[test]
fn method_with_args() {
    let src = "struct Box { v: i64\nfun add(d: i64) -> i64 { return self.v + d } }\nfun main() { val b: Box = Box { v: 40 }\nprint(b.add(2)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["42"]);
}

#[test]
fn methods_use_other_methods_and_fields() {
    let src = "struct Acc { n: i64\nfun inc() -> i64 { return self.n + 1 }\nfun inc2() -> i64 { return self.inc() + 1 } }\nfun main() { val a: Acc = Acc { n: 40 }\nprint(a.inc())\nprint(a.inc2()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["41", "42"]);
}

#[test]
fn method_arg_type_checked() {
    let src = "struct Box { v: i64\nfun add(d: i64) -> i64 { return self.v + d } }\nfun main() { val b: Box = Box { v: 1 }\nprint(b.add(true)) }";
    assert!(jade::lower_ssa(src).is_err(), "wrong method arg type rejected");
}
