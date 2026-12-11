// Jade: single inheritance -- a struct extends ONE parent and inherits its fields and
// methods; child literals supply inherited fields; methods can be overridden; the existing
// __type dispatch picks the most-derived override.
use easy_lang_compiler::jade;

#[test]
fn inherits_parent_fields() {
    let src = "struct Animal { name: i64 }\nstruct Dog : Animal { age: i64 }\nfun main() { val d: Dog = Dog { name: 5, age: 3 }\nprint(d.name + d.age) }";
    assert_eq!(jade::run(src).unwrap(), vec!["8"]);
}

#[test]
fn inherits_parent_methods() {
    let src = "struct Animal { legs: i64\nfun count() -> i64 { return self.legs } }\nstruct Dog : Animal { age: i64 }\nfun main() { val d: Dog = Dog { legs: 4, age: 3 }\nprint(d.count()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["4"]);
}

#[test]
fn child_can_override_method() {
    let src = "struct Animal { x: i64\nfun sound() -> i64 { return 1 } }\nstruct Dog : Animal { y: i64\nfun sound() -> i64 { return 2 } }\nfun main() { val a: Animal = Animal { x: 1 }\nval d: Dog = Dog { x: 1, y: 2 }\nprint(a.sound())\nprint(d.sound()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1", "2"]);
}

#[test]
fn multi_level_inheritance() {
    let src = "struct A { a: i64\nfun getA() -> i64 { return self.a } }\nstruct B : A { b: i64 }\nstruct C : B { c: i64 }\nfun main() { val x: C = C { a: 1, b: 2, c: 3 }\nprint(x.a + x.b + x.c)\nprint(x.getA()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["6", "1"]);
}

#[test]
fn missing_inherited_field_is_error() {
    let src = "struct Animal { name: i64 }\nstruct Dog : Animal { age: i64 }\nfun main() { val d: Dog = Dog { age: 3 }\nprint(d.age) }";
    assert!(jade::check(src).is_err(), "child literal must supply inherited fields");
}

#[test]
fn redeclared_parent_field_is_error() {
    let src = "struct Animal { name: i64 }\nstruct Dog : Animal { name: i64 }\nfun main() { }";
    assert!(jade::check(src).is_err(), "cannot redeclare an inherited field");
}

#[test]
fn unknown_parent_is_error() {
    let src = "struct Dog : Nope { age: i64 }\nfun main() { }";
    assert!(jade::check(src).is_err(), "parent must exist");
}

#[test]
fn two_struct_parents_is_error() {
    let src = "struct A { a: i64 }\nstruct B { b: i64 }\nstruct C : A, B { c: i64 }\nfun main() { }";
    assert!(jade::check(src).is_err(), "single inheritance only");
}
