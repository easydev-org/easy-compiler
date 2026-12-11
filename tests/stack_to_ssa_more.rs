use easy_lang_compiler::{basalt, opal, stack_to_ssa};
use easy_lang_compiler::ssa::Interp;
fn run_stack(p: easy_lang_compiler::ir::Program) -> Vec<String> {
    Interp::run_program(&stack_to_ssa::convert(&p).unwrap()).unwrap()
}
#[test]
fn basalt_fib_via_ssa() {
    let src = "func fib(n: i64) -> i64 { if n < 2 { return n }\nreturn fib(n-1) + fib(n-2) }\nfunc main() { print(fib(10)) }";
    let p = basalt::to_ir_program(src).unwrap();
    assert_eq!(run_stack(p), vec!["55".to_string()]);
}
#[test]
fn opal_arith_via_ssa() {
    let src = "print(2 + 3 * 4)\nprint(100 / 7)\nprint(10 % 3)";
    let p = opal::to_ir_program(src).unwrap();
    assert_eq!(run_stack(p), vec!["14".to_string(), "14".to_string(), "1".to_string()]);
}
