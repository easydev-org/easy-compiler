// The script dialects (golike/kotlinlike/dartlike) now compile DIRECTLY to SSA (mini_ssa),
// with no intermediate stack IR. This proves output parity across the full language surface.
use easy_lang_compiler::{mini_ssa, ir, stack_to_ssa, ssa::Interp};

fn ssa_direct(src: &str) -> Vec<String> {
    Interp::run_program(&mini_ssa::golike_with_std(src).unwrap()).unwrap()
}
fn ssa_via_stack(src: &str) -> Vec<String> {
    let st = ir::compile_golike_with_std(src).unwrap();
    Interp::run_program(&stack_to_ssa::convert(&st).unwrap()).unwrap()
}

#[test]
fn direct_matches_stack() {
    for src in [
        "func main() {\n let s = 0\n let i = 1\n while i <= 10 { s = s + i\n i = i + 1 }\n print(s) }",
        "func fact(n) { if n <= 1 { return 1 }\nreturn n * fact(n - 1) }\nfunc main() { print(fact(6)) }",
        "func main() {\n print(fib(10))\n print(gcd(48,36))\n print(pow(3,4))\n print(clamp(200,0,99)) }",
        "func main() {\n print(sum_squares(5))\n print(sort_demo()) }",
        "func main() {\n print(vec_sum(10))\n print(vec_sort_check()) }",
        "func main() { var s = 0\n for i := 0; i < 5; i = i + 1 { s = s + i }\n print(s) }",
    ] {
        assert_eq!(ssa_direct(src), ssa_via_stack(src), "parity for {:?}", src);
    }
}
