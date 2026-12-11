// Jade: generics via type erasure -- type parameters on functions and structs.
// `fun id<T>(x: T) -> T` and `struct Box<T> { v: T }`; `Box<i64>` / `S<str>` applications.
// The runtime is dynamically tagged (SVal), so type params are erased to wildcards at check
// time: they accept any concrete type while still catching structural mismatches.
use easy_lang_compiler::jade;

#[test]
fn generic_identity_function() {
    assert_eq!(jade::run("fun id<T>(x: T) -> T { return x }\nfun main() { print(id(42)) }").unwrap(), vec!["42"]);
    assert_eq!(jade::run("fun id<T>(x: T) -> T { return x }\nfun main() { print(id(\"hi\")) }").unwrap(), vec!["hi"]);
}

#[test]
fn generic_struct_literal_and_field() {
    assert_eq!(jade::run("struct Box<T> { v: T }\nfun main() { val b: Box<i64> = Box { v: 5 }\nprint(b.v) }").unwrap(), vec!["5"]);
    assert_eq!(jade::run("struct Box<T> { v: T }\nfun main() { val b: Box<str> = Box { v: \"s\" }\nprint(b.v) }").unwrap(), vec!["s"]);
}

#[test]
fn generic_function_over_generic_struct() {
    let src = "struct Pair<T> { a: T, b: T }\nfun first<T>(p: Pair<T>) -> T { return p.a }\nfun main() { val p: Pair<i64> = Pair { a: 3, b: 4 }\nprint(first(p)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3"]);
}

#[test]
fn two_type_params() {
    let src = "struct Pair<A, B> { x: A, y: B }\nfun take<A, B>(p: Pair<A, B>) -> A { return p.x }\nfun main() { val p: Pair<i64, str> = Pair { x: 9, y: \"z\" }\nprint(take(p)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["9"]);
}

#[test]
fn generic_used_in_collections() {
    let src = "fun twice<T>(x: T) -> T { return x }\nfun main() { val xs = [1,2,3]\nval ys = xs.map { v -> twice(v) }\nprint(ys.len())\nprint(ys[2]) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3", "3"]);
}

#[test]
fn call_site_inference_concretises_type_params() {
    // T is inferred from the call arguments, so the result is usable as i64/str.
    let src = "fun firstOf<T>(a: T, b: T) -> T { return a }\nfun main() { print(firstOf(21, 99))\nprint(firstOf(\"jade\", \"x\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["21", "jade"]);
    // the inferred result participates in arithmetic / collection ops
    let src2 = "fun id<T>(x: T) -> T { return x }\nfun main() { val xs = [1,2,3]\nval d = xs.map { v -> id(v) * 2 }\nprint(d.sum()) }";
    assert_eq!(jade::run(src2).unwrap(), vec!["12"]);
}

#[test]
fn concrete_mismatch_still_rejected() {
    // A non-generic signature still enforces types.
    let src = "fun add(x: i64) -> i64 { return x + 1 }\nfun main() { print(add(true)) }";
    assert!(jade::check(src).is_err());
}
