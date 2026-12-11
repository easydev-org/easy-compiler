// The script dialects (golike/kotlinlike/dartlike) compile DIRECTLY to SSA (mini_ssa), with
// no intermediate stack IR. This proves the stdlib surface runs correctly on the SSA path.
use easy_lang_compiler::{mini_ssa, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&mini_ssa::golike_with_std(src).unwrap()).unwrap()
}

#[test]
fn script_dialects_on_ssa() {
    assert_eq!(run("func main() {\n let s = 0\n let i = 1\n while i <= 10 { s = s + i\n i = i + 1 }\n print(s) }"), vec!["55".to_string()]);
    assert_eq!(run("func main() {\n print(fib(10))\n print(gcd(48,36))\n print(pow(3,4))\n print(clamp(200,0,99)) }"), vec!["55".to_string(), "12".to_string(), "81".to_string(), "99".to_string()]);
    assert_eq!(run("func main() {\n print(sum_squares(5))\n print(sort_demo()) }"), vec!["30".to_string(), "109".to_string()]);
    assert_eq!(run("func main() {\n print(vec_sum(10))\n print(vec_sort_check()) }"), vec!["45".to_string(), "109".to_string()]);
}
