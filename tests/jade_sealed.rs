// Jade: sealed hierarchies -- `sealed struct Base` restricts subclasses to the same file and
// enables exhaustive `when(x) { is A -> ..; is B -> .. }` (no `else` needed when all covered).
use easy_lang_compiler::jade;

#[test]
fn sealed_exhaustive_when() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Square : Shape { s: i64 }\nfun area(sh: Shape) -> i64 { return when sh { is Circle -> 3\nis Square -> 4 } }\nfun main() { print(area(Circle { r: 1 }))\nprint(area(Square { s: 1 })) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3", "4"]);
}

#[test]
fn sealed_when_with_else() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nfun main() { val s: Shape = Circle { r: 2 }\nprint(when s { is Circle -> 10\nelse -> 0 }) }";
    assert_eq!(jade::run(src).unwrap(), vec!["10"]);
}

#[test]
fn non_exhaustive_when_is_error() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Square : Shape { s: i64 }\nfun area(sh: Shape) -> i64 { return when sh { is Circle -> 1 } }\nfun main() { print(area(Circle { r: 1 })) }";
    let e = jade::check(src).unwrap_err();
    assert!(format!("{}", e).contains("non-exhaustive"), "got: {}", e);
}

#[test]
fn subtype_is_assignable_to_base() {
    assert_eq!(jade::run("sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nfun main() { val s: Shape = Circle { r: 5 }\nprint(s is Circle) }").unwrap(), vec!["true"]);
}

#[test]
fn sealed_three_variants() {
    let src = "sealed struct Expr { }\nstruct Num : Expr { v: i64 }\nstruct Add : Expr { a: i64 }\nstruct Neg : Expr { b: i64 }\nfun tag(e: Expr) -> str { return when e { is Num -> \"num\"\nis Add -> \"add\"\nis Neg -> \"neg\" } }\nfun main() { print(tag(Num { v: 1 }))\nprint(tag(Add { a: 2 }))\nprint(tag(Neg { b: 3 })) }";
    assert_eq!(jade::run(src).unwrap(), vec!["num", "add", "neg"]);
}
