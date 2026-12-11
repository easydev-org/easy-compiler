// Jade: enums -- `enum Color { RED, GREEN, BLUE }` with variant literals `Color.RED`,
// `.name` / `.ordinal`, structural equality, and `when` matching.
use easy_lang_compiler::jade;

#[test]
fn enum_name_and_ordinal() {
    assert_eq!(jade::run("enum Color { RED, GREEN, BLUE }\nfun main() { print(Color.GREEN.name) }").unwrap(), vec!["GREEN"]);
    assert_eq!(jade::run("enum Color { RED, GREEN, BLUE }\nfun main() { print(Color.RED.ordinal)\nprint(Color.BLUE.ordinal) }").unwrap(), vec!["0", "2"]);
}

#[test]
fn enum_equality() {
    assert_eq!(jade::run("enum Color { RED, GREEN, BLUE }\nfun main() { val a = Color.RED\nval b = Color.RED\nprint(a == b)\nprint(a == Color.BLUE) }").unwrap(), vec!["true", "false"]);
}

#[test]
fn enum_when_matching() {
    let src = "enum Color { RED, GREEN, BLUE }\nfun main() { val c = Color.GREEN\nval s = when c { Color.RED -> 1\nColor.GREEN -> 2\nelse -> 3 }\nprint(s) }";
    assert_eq!(jade::run(src).unwrap(), vec!["2"]);
    let src2 = "enum Color { RED, GREEN, BLUE }\nfun main() { val c = Color.BLUE\nprint(when c { Color.RED -> \"r\"\nColor.GREEN -> \"g\"\nelse -> \"b\" }) }";
    assert_eq!(jade::run(src2).unwrap(), vec!["b"]);
}

#[test]
fn enum_as_struct_field() {
    let src = "enum Status { OK, BAD }\nstruct R { st: Status }\nfun main() { val r: R = R { st: Status.OK }\nprint(r.st.name)\nprint(r.st.ordinal) }";
    assert_eq!(jade::run(src).unwrap(), vec!["OK", "0"]);
}

#[test]
fn unknown_variant_is_error() {
    let src = "enum Color { RED, GREEN }\nfun main() { print(Color.BLUE.name) }";
    assert!(jade::check(src).is_err(), "unknown enum variant must be rejected");
}

#[test]
fn enum_in_list_map() {
    let src = "enum Color { RED, GREEN, BLUE }\nfun main() { val cs = [Color.RED, Color.GREEN, Color.BLUE]\nprint(cs.len())\nprint(cs[2].name) }";
    assert_eq!(jade::run(src).unwrap(), vec!["3", "BLUE"]);
}
