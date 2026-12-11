// Jade: statement lambda bodies -- a lambda body may be a sequence of statements ending in a tail
// expression (desugared to Expr::StmtBlock). This lets `let`/lambda blocks use intermediate `val`s.
// (Note: closures capture by value, so side effects on OUTER locals don't propagate; this affects
// `also` for scalar mutation, which is documented rather than relied on here.)
use easy_lang_compiler::jade;

#[test]
fn let_with_intermediate_val() {
    assert_eq!(jade::run("fun main() { print(5.let { x -> val y = x * 2\ny + 1 }) }").unwrap(), vec!["11"]);
}

#[test]
fn let_multi_statement_block() {
    assert_eq!(jade::run("fun main() { val r = 3.let { x -> val a = x + 1\nval b = a * 2\nb }\nprint(r) }").unwrap(), vec!["8"]);
}

#[test]
fn fold_body_with_statements() {
    let src = "fun main() { print([1,2,3].fold(0) { acc, x -> val y = x * 2\nacc + y }) }";
    // (1*2)+(2*2)+(3*2) = 12
    assert_eq!(jade::run(src).unwrap(), vec!["12"]);
}
