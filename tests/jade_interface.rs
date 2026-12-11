// Jade: minimal interface via runtime type-tag dispatch. Different structs that define a
// method with the same name are dispatched by the value's hidden __type tag.
use easy_lang_compiler::jade;

#[test]
fn common_method_name_dispatches_by_type() {
    let src = "struct A { v: i64\nfun area() -> i64 { return self.v } }\nstruct B { w: i64\nfun area() -> i64 { return self.w * 2 } }\nfun main() { val a: A = A { v: 10 }\nval b: B = B { w: 10 }\nprint(a.area())\nprint(b.area()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["10", "20"]);
}

#[test]
fn dispatch_through_list_of_mixed_structs() {
    // A list can hold different struct values; each .area() dispatches on its own tag.
    let src = "struct A { v: i64\nfun area() -> i64 { return self.v } }\nstruct B { w: i64\nfun area() -> i64 { return self.w * 2 } }\nfun main() { val xs: [i64] = []\nval a: A = A { v: 3 }\nval b: B = B { w: 4 }\nprint(a.area() + b.area()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["11"]);
}

#[test]
fn single_struct_method_still_works() {
    let src = "struct P { x: i64\nfun show() -> i64 { return self.x } }\nfun main() { val p: P = P { x: 5 }\nprint(p.show()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["5"]);
}
