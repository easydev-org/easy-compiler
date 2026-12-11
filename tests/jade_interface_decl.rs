// Jade: explicit `interface I { fun m(...) -> T }` + `struct X : I` implementation clauses,
// with compile-time conformance checking and __type dispatch on shared methods.
use easy_lang_compiler::jade;

#[test]
fn interface_decl_and_dispatch() {
    let src = "interface Shape { fun area() -> i64 }\nstruct Circle : Shape { r: i64\nfun area() -> i64 { return 3 * self.r * self.r } }\nstruct Square : Shape { s: i64\nfun area() -> i64 { return self.s * self.s } }\nfun main() { val c: Circle = Circle { r: 2 }\nval q: Square = Square { s: 3 }\nprint(c.area())\nprint(q.area()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["12", "9"]);
}

#[test]
fn missing_method_is_a_compile_error() {
    let src = "interface Shape { fun area() -> i64\nfun name() -> i64 }\nstruct Circle : Shape { r: i64\nfun area() -> i64 { return self.r } }\nfun main() { }";
    let e = jade::check(src).unwrap_err();
    assert!(format!("{}", e).contains("does not implement"), "got: {}", e);
}

#[test]
fn unknown_interface_is_a_compile_error() {
    let src = "struct Circle : Nope { r: i64\nfun area() -> i64 { return self.r } }\nfun main() { }";
    assert!(jade::check(src).is_err());
}

#[test]
fn full_conformance_accepted() {
    let src = "interface Named { fun name() -> i64 }\nstruct P : Named { id: i64\nfun name() -> i64 { return self.id } }\nfun main() { val p: P = P { id: 7 }\nprint(p.name()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["7"]);
}
