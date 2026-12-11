use easy_lang_compiler::{ir, stack_to_ssa, ssa::Interp};
#[test]
fn stdlib_while_first_statement_runs_on_ssa() {
    // gcd's body begins with `while`, so pc 0 is both the entry and a loop back-edge target
    // (stack height 0 vs args). The synthetic prologue block keeps them separate.
    let src = "func main() {\n print(fib(10))\n print(gcd(48,36))\n print(pow(3,4))\n print(clamp(200,0,99))\n}\n";
    let p = ir::compile_golike_with_std(src).unwrap();
    let s = stack_to_ssa::convert(&p).unwrap();
    assert_eq!(Interp::run_program(&s).unwrap(), vec!["55","12","81","99"].iter().map(|x|x.to_string()).collect::<Vec<_>>());
}
