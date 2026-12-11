// Jade: `is` type tests -- `x is Dog` checks the runtime type tag of a struct/enum value.
use easy_lang_compiler::jade;

#[test]
fn struct_is() {
    let src = "struct Dog { age: i64 }\nstruct Cat { lives: i64 }\nfun main() { val d: Dog = Dog { age: 3 }\nprint(d is Dog)\nprint(d is Cat) }";
    assert_eq!(jade::run(src).unwrap(), vec!["true", "false"]);
}

#[test]
fn enum_is() {
    assert_eq!(jade::run("enum Color { RED, GREEN }\nfun main() { val c = Color.RED\nprint(c is Color) }").unwrap(), vec!["true"]);
}

#[test]
fn is_with_not_and_if() {
    let src = "struct A { x: i64 }\nstruct B { y: i64 }\nfun main() { val b: B = B { y: 1 }\nprint(!(b is A))\nif b is B { print(1) } else { print(0) } }";
    assert_eq!(jade::run(src).unwrap(), vec!["true", "1"]);
}

#[test]
fn is_through_interface_typed_value() {
    // past a common parent: the runtime type tag still reflects the concrete struct
    let src = "struct Animal { n: i64 }\nstruct Dog : Animal { a: i64 }\nfun main() { val d: Dog = Dog { n: 1, a: 2 }\nprint(d is Dog)\nprint(d is Animal) }";
    // d is a Dog record with __type "Dog"
    assert_eq!(jade::run(src).unwrap(), vec!["true", "false"]);
}

#[test]
fn unknown_is_type_rejected() {
    let src = "struct A { x: i64 }\nfun main() { val a: A = A { x: 1 }\nprint(a is Nope) }";
    assert!(jade::check(src).is_err(), "`is` on an unknown type must be rejected");
}

#[test]
fn is_result_is_bool() {
    let src = "struct P { x: i64 }\nfun main() { val p: P = P { x: 1 }\nval ok: bool = p is P\nprint(ok) }";
    assert_eq!(jade::run(src).unwrap(), vec!["true"]);
}
