// Basalt now compiles DIRECTLY to SSA (its go-like IR text goes through mini_ssa), so it no
// longer needs the stack IR / stack_to_ssa to reach SSA. Parity with the old stack path.
use easy_lang_compiler::{basalt, ssa::Interp};

fn direct(src: &str) -> Vec<String> { Interp::run_program(&basalt::to_ssa(src).unwrap()).unwrap() }

#[test]
fn basalt_direct_ssa() {
    assert_eq!(direct("func main() { print(6*7) }"), vec!["42".to_string()]);
    assert_eq!(direct("func main() -> i64 {\n var s = 0\n for i := 0; i < 10; i = i + 1 { s = s + i }\n print(s)\n return s\n}"), vec!["45".to_string()]);
    assert_eq!(direct("func sq(x) { return x * x }\nfunc main() { print(sq(7) + sq(3)) }"), vec!["58".to_string()]);
}
