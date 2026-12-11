use easy_lang_compiler::{flint_ssa, ssa::Interp};

fn interp(src: &str) -> Vec<String> {
    let p = flint_ssa::lower_ssa(src).unwrap();
    Interp::run_program(&p).unwrap()
}

#[test]
fn flint_scalar_arith() {
    // print an expression (Flint `print(expr)` as a call)
    assert_eq!(interp("fn main() -> i64 { print(1 + 2 * 3); return 0; }"), vec!["7".to_string()]);
}

#[test]
fn flint_scalar_while() {
    let src = "fn main() -> i64 { let s = 0; let i = 1; while i <= 5 { s = s + i; i = i + 1; } print(s); return 0; }";
    assert_eq!(interp(src), vec!["15".to_string()]);
}

#[test]
fn flint_scalar_fn_call() {
    let src = "fn sq(x: i64) -> i64 { return x * x; } fn main() -> i64 { print(sq(7)); return 0; }";
    assert_eq!(interp(src), vec!["49".to_string()]);
}

#[test]
fn flint_return_value() {
    // main returns 42 -> capture via run_program_full isn't exposed for return; verify lowering
    let p = flint_ssa::lower_ssa("fn main() -> i64 { return 42; }").unwrap();
    assert_eq!(p.funcs[0].name, "main");
    assert!(!p.funcs[0].blocks.is_empty());
}
