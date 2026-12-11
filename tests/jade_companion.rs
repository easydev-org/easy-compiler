// Jade: companion objects -- `companion object { val ..; fun .. }` inside a struct/data class,
// accessed statically as `Type.member`. Reuses the object-singleton rewrite machinery.
use easy_lang_compiler::jade;

#[test]
fn companion_val() {
    assert_eq!(jade::run("struct Foo { x: i64\ncompanion object { val def = 42 } }\nfun main() { print(Foo.def) }").unwrap(), vec!["42"]);
}

#[test]
fn companion_factory_method() {
    let src = "struct Foo { x: i64\ncompanion object { fun make(v: i64) -> Foo { return Foo { x: v } } } }\nfun main() { val f = Foo.make(7)\nprint(f.x) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7"]);
}

#[test]
fn companion_val_and_method() {
    let src = "struct C { companion object { val base = 100\nfun plus(n: i64) -> i64 { return C.base + n } } }\nfun main() { print(C.base)\nprint(C.plus(5)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["100", "105"]);
}

#[test]
fn data_class_companion() {
    assert_eq!(jade::run("data class P(x: i64) { companion object { val origin = 0 } }\nfun main() { print(P.origin) }").unwrap(), vec!["0"]);
}

#[test]
fn companion_method_with_defaults() {
    let src = "struct M { companion object { fun add(a: i64, b: i64 = 10) -> i64 { return a + b } } }\nfun main() { print(M.add(5))\nprint(M.add(5, 1)) }";
    assert_eq!(jade::run(src).unwrap(), vec!["15", "6"]);
}
