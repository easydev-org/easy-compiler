// Jade: a real module system -- `import std` (and std is included implicitly by default). The
// std module is ordinary Jade source (extension functions), not VM builtins. Unknown modules error.
use easy_lang_compiler::jade;

#[test]
fn std_is_implicit() {
    assert_eq!(jade::run("fun main() { print([1,2,3].sum()) }").unwrap(), vec!["6"]);
    assert_eq!(jade::run("fun main() { print([3,1,2].sorted().join(\"-\")) }").unwrap(), vec!["1-2-3"]);
}

#[test]
fn explicit_import_std() {
    assert_eq!(jade::run("import std\nfun main() { print([1,2,3,4].total()) }").unwrap(), vec!["10"]);
    assert_eq!(jade::run("import std\nfun main() { print([1,2,3].map { x -> x * 2 }.sum()) }").unwrap(), vec!["12"]);
}

#[test]
fn import_composes_with_user_code() {
    let src = "import std\nfun dbl(x: i64) -> i64 { return x * 2 }\nfun main() { print([1,2,3].map { x -> dbl(x) }.sum()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["12"]);
}

#[test]
fn unknown_module_is_error() {
    let e = jade::check("import nope\nfun main() { print(1) }").unwrap_err();
    assert!(format!("{}", e).contains("unknown module"), "got: {}", e);
}
