// Jade: generic upper bounds -- `fun f<T : Number>(x: T)` lets a constrained type param use
// arithmetic and comparisons (erasure keeps the runtime unchanged; the bound is a check-time
// capability). An unbounded T still cannot do arithmetic (correct, matches Kotlin).
use easy_lang_compiler::jade;

#[test]
fn bounded_param_arithmetic() {
    assert_eq!(jade::run("fun add<T: Number>(x: T) -> T { return x + x }\nfun main() { print(add(5)) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("fun dbl<T : Number>(x: T) -> T { return x * 2 }\nfun main() { print(dbl(21)) }").unwrap(), vec!["42"]);
    assert_eq!(jade::run("fun neg<T : Number>(x: T) -> T { return 0 - x }\nfun main() { print(neg(5)) }").unwrap(), vec!["-5"]);
}

#[test]
fn bounded_param_comparison_and_inference() {
    let src = "fun maxOf<T : Comparable>(a: T, b: T) -> T { if a > b { return a } else { return b } }\nfun main() { print(maxOf(3, 9))\nprint(maxOf(11, 4)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["9", "11"]);
}

#[test]
fn bounded_in_higher_order_chain() {
    let src = "fun sq<T : Number>(x: T) -> T { return x * x }\nfun main() { val xs = [1,2,3]\nval s = xs.map { v -> sq(v) }\nprint(s.sum()) }";
    // 1+4+9 = 14
    assert_eq!(jade::run(src).unwrap(), vec!["14"]);
}

#[test]
fn bounded_generic_struct_method() {
    let src = "struct Box<T : Number> { v: T\nfun twice() -> T { return self.v + self.v } }\nfun main() { val b: Box<i64> = Box { v: 10 }\nprint(b.twice()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["20"]);
}

#[test]
fn unbounded_param_arithmetic_rejected() {
    let src = "fun bad<T>(x: T) -> T { return x * 2 }\nfun main() { print(bad(3)) }";
    assert!(jade::check(src).is_err(), "unbounded T must not use arithmetic");
}
