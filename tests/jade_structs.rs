// Jade step A: user-defined record types `struct Name { f: T, ... }` with construction,
// field read, and (for `var`) field write. This is the first user-defined data type.
use easy_lang_compiler::jade;

#[test]
fn struct_construct_and_read() {
    assert_eq!(jade::run("struct P { x: i64, y: i64 }\nfun main() { val p: P = P { x: 3, y: 4 }\nprint(p.x + p.y) }").unwrap(), vec!["7"]);
}

#[test]
fn struct_field_write_needs_var() {
    // var struct: field write works (value semantics: rebinds to updated copy)
    assert_eq!(jade::run("struct P { x: i64, y: i64 }\nfun main() { var p: P = P { x: 3, y: 4 }\np.x = 10\nprint(p.x + p.y) }").unwrap(), vec!["14"]);
    // val struct: field write rejected
    assert!(jade::lower_ssa("struct P { x: i64 }\nfun main() { val p: P = P { x: 3 }\np.x = 10\nprint(p.x) }").is_err(), "val struct is immutable");
}

#[test]
fn struct_type_checked() {
    assert!(jade::lower_ssa("struct P { x: i64, y: i64 }\nfun main() { val p: P = P { x: 3 }\nprint(p.x) }").is_err(), "missing field rejected");
    assert!(jade::lower_ssa("struct P { x: i64 }\nfun main() { val p: P = P { x: true }\nprint(p.x) }").is_err(), "field type mismatch rejected");
}

#[test]
fn structs_in_functions_and_lists() {
    let src = "struct P { x: i64 }\nfun getx(p: P) -> i64 { return p.x }\nfun main() { val ps: [P] = [P { x: 1 }, P { x: 2 }]\nprint(getx(ps[0]) + getx(ps[1])) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3"]);
}
