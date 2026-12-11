// Jade: string methods (Kotlin/Swift-style `s.method(args)`).
use easy_lang_compiler::jade;
fn out(s: &str) -> Vec<String> { jade::run(&format!("fun main() {{ {} }}", s)).unwrap() }

#[test]
fn case_and_trim() {
    assert_eq!(out("print(\"hello\".upper())"), vec!["HELLO"]);
    assert_eq!(out("print(\"WORLD\".lower())"), vec!["world"]);
    assert_eq!(out("print(\"  x  \".trim())"), vec!["x"]);
}

#[test]
fn search_and_replace() {
    assert_eq!(out("print(\"hello\".contains(\"ell\"))\nprint(\"hello\".contains(\"xyz\"))"), vec!["true", "false"]);
    assert_eq!(out("print(\"hello\".starts_with(\"he\"))"), vec!["true"]);
    assert_eq!(out("print(\"hello\".find(\"ll\"))"), vec!["2"]);
    assert_eq!(out("print(\"a-b-c\".replace(\"-\", \",\"))"), vec!["a,b,c"]);
}

#[test]
fn split_and_substring_and_len() {
    assert_eq!(out("val p: [str] = \"a,b,c\".split(\",\")\nprint(len(p))\nprint(p[1])"), vec!["3", "b"]);
    assert_eq!(out("print(\"hello\".substring(1, 4))"), vec!["ell"]);
    assert_eq!(out("print(\"hello\".len())"), vec!["5"]);
}

#[test]
fn non_string_receiver_rejected() {
    assert!(jade::lower_ssa("fun main() { print((5).upper()) }").is_err());
    assert!(jade::lower_ssa("fun main() { print(\"x\".bogus()) }").is_err());
}
