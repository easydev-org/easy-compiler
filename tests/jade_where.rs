// Jade: generic multi-bounds via a `where` clause: `where T : A, B`. Each bound name is recorded
// per type parameter; a numeric bound enables arithmetic/comparison on T.
use easy_lang_compiler::jade;

#[test]
fn where_multi_bound() {
    let src = "fun add<T>(a: T, b: T) -> bool where T : Number, Comparable { return a + b > a }\nfun main() { print(add(3, 4)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["true"]);
}

#[test]
fn where_max_of_two() {
    let src = "fun maxOf<T>(a: T, b: T) -> T where T : Number, Comparable { if a > b { return a } else { return b } }\nfun main() { print(maxOf(3, 9)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["9"]);
}

#[test]
fn where_two_type_params() {
    let src = "fun f<T, U>(a: T, b: U) -> T where T : Comparable { return a }\nfun main() { print(f(3, \"x\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3"]);
}

#[test]
fn where_type_error_rejected() {
    // Without a numeric bound, arithmetic on T is rejected.
    let src = "fun bad<T>(x: T) -> T where T : Comparable { return x * 2 }\nfun main() { print(bad(3)) }";
    assert!(jade::check(src).is_err());
}

#[test]
fn inline_single_bound_still_works() {
    assert_eq!(jade::run("fun sq<T : Number>(x: T) -> T { return x * x }\nfun main() { print(sq(5)) }").unwrap(), vec!["25"]);
}
