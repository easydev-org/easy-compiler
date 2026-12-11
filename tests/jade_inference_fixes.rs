// Jade: inference fixes -- (1) a `var` list initialized from a function call keeps its real type
// (not mis-boxed and not mistaken for an unknown), so its methods resolve; (2) a statement led by a
// list literal (`[...].forEach { .. }`) parses and runs.
use easy_lang_compiler::jade;

#[test]
fn var_list_from_call_keeps_type() {
    let src = "fun mk() -> [i64] { return [1,2,3] }\nfun main() { var xs = mk()\nprint(xs.join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1-2-3"]);
    let src2 = "fun mk() -> [i64] { return [1,2,3] }\nfun main() { var xs = mk()\nxs[0] = 9\nprint(xs.join(\"-\")) }";
    assert_eq!(jade::run(src2).unwrap(), vec!["9-2-3"]);
}

#[test]
fn list_literal_statement_receiver() {
    assert_eq!(jade::run("fun main() { [1,2,3].forEach { x -> print(x) } }").unwrap(), vec!["1", "2", "3"]);
    assert_eq!(jade::run("fun main() { print([1,2,3].sum()) }").unwrap(), vec!["6"]);
}

#[test]
fn call_result_method_and_chain() {
    let src = "fun xs() -> [i64] { return [3,1,2] }\nfun main() { print(xs().sorted().join(\"-\")) }";
    assert_eq!(jade::run(src).unwrap(), vec!["1-2-3"]);
}
