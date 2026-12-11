// Jade: extension functions are receiver-type-dispatched -- same-named extensions on different
// receivers coexist (e.g. [i64].join and [str].join).
use easy_lang_compiler::jade;

#[test]
fn same_name_ext_on_int_and_str_lists() {
    // both come from the std module ([i64].join and [str].join)
    assert_eq!(jade::run("fun main() { print([1,2,3].join(\"-\")) }").unwrap(), vec!["1-2-3"]);
    assert_eq!(jade::run("fun main() { print([\"a\",\"b\",\"c\"].join(\",\")) }").unwrap(), vec!["a,b,c"]);
    // together in one program
    assert_eq!(jade::run("fun main() { print([1,2].join(\"-\"))\nprint([\"x\",\"y\"].join(\"+\")) }").unwrap(), vec!["1-2", "x+y"]);
}

#[test]
fn user_defined_same_name_on_two_receivers() {
    let src = "fun [i64].tag() -> str { return \"int\" }\nfun [str].tag() -> str { return \"str\" }\nfun main() { print([1,2].tag())\nprint([\"a\"].tag()) }";
    assert_eq!(jade::run(src).unwrap(), vec!["int", "str"]);
}
