// Jade step A: basic list data structure ([T]) with literals, indexing, and len(),
// type-checked (elements share a type; index is i64).
use easy_lang_compiler::jade;

#[test]
fn list_literal_len_index() {
    assert_eq!(jade::run("fun main() { val xs: [i64] = [1, 2, 3]\nprint(len(xs)) }").unwrap(), vec!["3"]);
    assert_eq!(jade::run("fun main() { val xs: [i64] = [10, 20, 30]\nprint(xs[1]) }").unwrap(), vec!["20"]);
    assert_eq!(jade::run("fun main() { val xs: [i64] = []\nprint(len(xs)) }").unwrap(), vec!["0"]);
}

#[test]
fn list_with_loop() {
    let src = "fun main() { val xs: [i64] = [1,2,3,4]\nvar s: i64 = 0\nvar i: i64 = 0\nwhile i < len(xs) { s = s + xs[i]\ni = i + 1 }\nprint(s) }";
    assert_eq!(jade::run(src).unwrap(), vec!["10"]);
}

#[test]
fn list_type_errors() {
    assert!(jade::lower_ssa("fun main() { val xs: [i64] = [1, true]\nprint(len(xs)) }").is_err(), "mixed element types rejected");
    assert!(jade::lower_ssa("fun main() { val xs: [i64] = 5\nprint(len(xs)) }").is_err(), "non-list rejected");
    assert!(jade::lower_ssa("fun main() { val xs: [i64] = [1]\nprint(xs[true]) }").is_err(), "non-i64 index rejected");
}

#[test]
fn list_element_assignment() {
    // var list is mutable: xs[i] = v
    assert_eq!(jade::run("fun main() { var xs: [i64] = [1, 2, 3]\nxs[1] = 20\nprint(xs[1]) }").unwrap(), vec!["20"]);
    // build a list in a loop
    let build = "fun main() { var xs: [i64] = [0,0,0,0]\nvar i: i64 = 0\nwhile i < 4 { xs[i] = i * i\ni = i + 1 }\nvar s: i64 = 0\ni = 0\nwhile i < 4 { s = s + xs[i]\ni = i + 1 }\nprint(s) }";
    assert_eq!(jade::run(build).unwrap(), vec!["14"]);
}

#[test]
fn val_list_is_immutable() {
    assert!(jade::lower_ssa("fun main() { val xs: [i64] = [1,2,3]\nxs[0] = 9\nprint(xs[0]) }").is_err(), "val list cannot be mutated");
    assert!(jade::lower_ssa("fun main() { var xs: [i64] = [1,2,3]\nxs[0] = true\nprint(xs[0]) }").is_err(), "element type mismatch rejected");
}
